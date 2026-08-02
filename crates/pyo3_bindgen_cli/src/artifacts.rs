use std::{
    fmt,
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub(crate) enum IrArtifactOpenError {
    Read(io::Error),
    Revalidation(String),
}

impl fmt::Display for IrArtifactOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => error.fmt(formatter),
            Self::Revalidation(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for IrArtifactOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::Revalidation(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ArtifactPathKind {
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

pub(crate) struct ArtifactPath {
    pub(crate) kind: ArtifactPathKind,
    pub(crate) absolute: PathBuf,
    pub(crate) resolved: PathBuf,
    pub(crate) identity_key: Vec<u8>,
    pub(crate) snapshot_file_identity: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CurrentArtifactIdentity {
    pub(crate) resolved: PathBuf,
    pub(crate) identity_key: Vec<u8>,
    pub(crate) existing_file_identity: Option<Vec<u8>>,
}

impl CurrentArtifactIdentity {
    pub(crate) fn from_absolute(absolute: &Path) -> Result<Self, String> {
        let resolved = artifact_identity_path(absolute)?;
        let identity_key = artifact_identity_key(&resolved)?;
        let existing_file_identity = current_file_identity(&resolved)?;
        Ok(Self {
            resolved,
            identity_key,
            existing_file_identity,
        })
    }
}

impl ArtifactPath {
    pub(crate) fn snapshot(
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

    pub(crate) fn resolved(&self) -> &Path {
        &self.resolved
    }

    pub(crate) fn absolute(&self) -> &Path {
        &self.absolute
    }

    pub(crate) fn current_identity(&self) -> Result<CurrentArtifactIdentity, String> {
        validate_artifact_path_syntax(self.kind, &self.absolute)?;
        CurrentArtifactIdentity::from_absolute(&self.absolute)
    }

    pub(crate) fn revalidate(&self) -> Result<(), String> {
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

    pub(crate) fn revalidate_file_identity(&self, current_path: &Path) -> Result<(), String> {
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

pub(crate) fn artifact_revalidation_identity_matches(snapshot: &Path, current: &Path) -> bool {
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

pub(crate) fn open_ir_artifact_file(path: &ArtifactPath) -> Result<File, IrArtifactOpenError> {
    let file = File::open(path.absolute()).map_err(|error| {
        if path.snapshot_file_identity.is_some()
            && matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        {
            IrArtifactOpenError::Revalidation(format!(
                "{} path {} changed identity during generation: {error}",
                path.kind.argument(),
                path.absolute().display()
            ))
        } else {
            IrArtifactOpenError::Read(error)
        }
    })?;
    let metadata = file.metadata().map_err(|error| {
        IrArtifactOpenError::Revalidation(format!(
            "Failed to inspect opened --ir artifact {}: {error}",
            path.absolute().display()
        ))
    })?;
    if metadata.is_file() {
        let opened_file_identity = opened_file_identity(&file, path.absolute())
            .map_err(IrArtifactOpenError::Revalidation)?;
        if path.snapshot_file_identity.as_ref() == Some(&opened_file_identity) {
            Ok(file)
        } else {
            Err(IrArtifactOpenError::Revalidation(format!(
                "{} path {} changed identity during generation",
                path.kind.argument(),
                path.absolute().display()
            )))
        }
    } else {
        Err(IrArtifactOpenError::Revalidation(
            "the opened --ir artifact is not a regular file".to_owned(),
        ))
    }
}

pub(crate) struct ArtifactPaths {
    pub(crate) ir: Option<ArtifactPath>,
    pub(crate) output: Option<ArtifactPath>,
    pub(crate) report: Option<ArtifactPath>,
}

impl ArtifactPaths {
    pub(crate) fn snapshot(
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
        Ok(())
    }

    /// Re-resolve every path immediately before any externally visible read or delivery.
    ///
    /// Checking the whole set catches path changes observable at revalidation and prevents
    /// a later report from knowingly aliasing an output already delivered. Locks coordinate
    /// cooperating CLI processes; callers must keep parent directories trusted and stable
    /// against uncooperative concurrent renames until the operation completes.
    pub(crate) fn revalidate(&self) -> Result<(), String> {
        for path in [self.ir.as_ref(), self.output.as_ref(), self.report.as_ref()]
            .into_iter()
            .flatten()
        {
            path.revalidate()?;
        }
        self.validate_distinct()
    }

    /// Revalidate a frozen report destination for a failure-recovery write.
    ///
    /// The report must still resolve to its frozen, safe destination. IR and output paths
    /// may have changed after their failed operation, so recovery compares only their current
    /// identities with the current report identity (path-key and existing-file aliases).
    /// Locks protect cooperating writers; callers must keep artifact parent directories
    /// trusted and stable against uncooperative concurrent renames until recovery completes.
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
        let report_current = report.current_identity()?;

        if let (Some(ir), Some(ir_path)) = (ir.as_ref(), self.ir.as_ref()) {
            reject_current_artifact_collision(ir, &report_current, ir_path, report)?;
        }
        if let (Some(output), Some(output_path)) = (output.as_ref(), self.output.as_ref()) {
            reject_current_artifact_collision(output, &report_current, output_path, report)?;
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
            left.kind.argument(),
            right.kind.argument(),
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
            left_path.kind.argument(),
            right_path.kind.argument(),
            right.resolved.display()
        ));
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn current_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    existing_file_identity(path)
}

#[cfg(not(any(unix, windows)))]
fn current_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    Err(format!(
        "Failed to inspect artifact identity {}: stable file identity is unsupported on this platform",
        path.display()
    ))
}

#[cfg(unix)]
pub(crate) fn existing_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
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
pub(crate) fn existing_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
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
pub(crate) fn windows_legacy_file_identity_is_sound(file_system_name: &[u16]) -> bool {
    wide_eq_ignore_ascii_case(file_system_name, b"NTFS")
}

#[cfg(windows)]
pub(crate) fn windows_file_id_identity(volume_serial: u64, file_id: &[u8; 16]) -> Vec<u8> {
    let mut identity = b"windows-file-id-128\0".to_vec();
    identity.extend_from_slice(&volume_serial.to_le_bytes());
    identity.extend_from_slice(file_id);
    identity
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn existing_file_identity(_path: &Path) -> Result<Option<Vec<u8>>, String> {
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
pub(crate) fn validate_windows_artifact_path(path: &Path) -> Result<(), String> {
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
pub(crate) fn validate_windows_artifact_component(component: &[u16]) -> Result<(), &'static str> {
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
pub(crate) fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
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
pub(crate) fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
    Ok(conservative_casefold_identity_key(path))
}

#[cfg(any(unix, test))]
pub(crate) fn conservative_casefold_identity_key(path: &Path) -> Vec<u8> {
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
pub(crate) fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
    Ok(path.to_string_lossy().into_owned().into_bytes())
}

#[cfg(windows)]
pub(crate) fn windows_lexically_normalized_absolute_path(path: &Path) -> Result<PathBuf, String> {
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

pub(crate) fn artifact_identity_path(path: &Path) -> Result<PathBuf, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_artifact_recovery_{name}_{}_{}",
            std::process::id(),
            TEST_DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn recovery_allows_changed_ir_identity_for_distinct_report() {
        let directory = test_directory("changed_ir");
        let ir = directory.join("schema.json");
        let report = directory.join("report.json");
        std::fs::write(&ir, "old").unwrap();
        std::fs::write(&report, "old report").unwrap();
        let paths = ArtifactPaths::snapshot(Some(&ir), None, Some(&report)).unwrap();

        std::fs::remove_file(&ir).unwrap();
        std::fs::write(&ir, "new").unwrap();

        paths
            .revalidate_report_for_recovery()
            .expect("recovery must not require the failed IR inode");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn recovery_rejects_current_hardlink_alias() {
        let directory = test_directory("hardlink_alias");
        let ir = directory.join("schema.json");
        let report = directory.join("report.json");
        std::fs::write(&ir, "schema").unwrap();
        let paths = ArtifactPaths::snapshot(Some(&ir), None, Some(&report)).unwrap();
        std::fs::hard_link(&ir, &report).unwrap();

        let error = paths
            .revalidate_report_for_recovery()
            .expect_err("a report hardlink to the current IR must be rejected");
        assert!(
            error.contains("must refer to different files"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn recovery_rejects_current_path_key_alias() {
        use std::os::unix::fs::symlink;

        let directory = test_directory("path_alias");
        let ir = directory.join("schema.json");
        let report = directory.join("report.json");
        let alias_target = directory.join("REPORT.JSON");
        std::fs::write(&ir, "schema").unwrap();
        let paths = ArtifactPaths::snapshot(Some(&ir), None, Some(&report)).unwrap();

        std::fs::remove_file(&ir).unwrap();
        std::fs::write(&alias_target, "not the report").unwrap();
        symlink(&alias_target, &ir).unwrap();

        let error = paths
            .revalidate_report_for_recovery()
            .expect_err("a current path-key alias must be rejected");
        assert!(
            error.contains("must refer to different files"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn recovery_rejects_retargeted_report_parent() {
        use std::os::unix::fs::symlink;

        let directory = test_directory("retargeted_report");
        let parent = directory.join("report-parent");
        let replacement_parent = directory.join("replacement-parent");
        let ir = directory.join("schema.json");
        let report = parent.join("report.json");
        std::fs::create_dir(&parent).unwrap();
        std::fs::create_dir(&replacement_parent).unwrap();
        std::fs::write(&ir, "schema").unwrap();
        let paths = ArtifactPaths::snapshot(Some(&ir), None, Some(&report)).unwrap();

        std::fs::rename(&parent, directory.join("original-report-parent")).unwrap();
        symlink(&replacement_parent, &parent).unwrap();

        let error = paths
            .revalidate_report_for_recovery()
            .expect_err("a retargeted report parent must be rejected");
        assert!(
            error.contains("changed identity during generation"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}
