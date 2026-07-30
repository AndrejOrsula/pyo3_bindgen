//! Canonical formatting, comparison, and durable publication of generated artifacts.

use crate::{stable_hash, PyBindgenResult};
use proc_macro2::TokenStream;
use std::fs::OpenOptions;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

// Win32 `ReplaceFileW` partial-transition errors. Keep the documented numeric
// values available to host tests even when `windows-sys` is not a host dependency.
#[cfg(any(test, windows))]
const ERROR_UNABLE_TO_MOVE_REPLACEMENT: i32 = 1176;
#[cfg(any(test, windows))]
const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedFileState {
    Unchanged,
    #[cfg(any(test, windows))]
    ReplacementPreserved(PartialReplaceState),
}

#[cfg(any(test, windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartialReplaceState {
    DestinationMayBeAbsent,
    DestinationMovedAndMetadataInherited,
}

#[derive(Debug)]
struct ReplaceFailure {
    error: io::Error,
    staged_file: StagedFileState,
}

impl ReplaceFailure {
    fn unchanged(error: io::Error) -> Self {
        Self {
            error,
            staged_file: StagedFileState::Unchanged,
        }
    }

    #[cfg(any(test, windows))]
    fn from_windows_error(error: io::Error) -> Self {
        let staged_file = match error.raw_os_error() {
            Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT) => {
                StagedFileState::ReplacementPreserved(PartialReplaceState::DestinationMayBeAbsent)
            }
            Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => StagedFileState::ReplacementPreserved(
                PartialReplaceState::DestinationMovedAndMetadataInherited,
            ),
            _ => StagedFileState::Unchanged,
        };
        Self { error, staged_file }
    }

    fn finish(self, staged: &Path) -> io::Error {
        match self.staged_file {
            StagedFileState::Unchanged => {
                let _ = std::fs::remove_file(staged);
                self.error
            }
            #[cfg(any(test, windows))]
            StagedFileState::ReplacementPreserved(partial_state) => {
                let documented_state = match partial_state {
                    PartialReplaceState::DestinationMayBeAbsent => {
                        "destination may be absent"
                    }
                    PartialReplaceState::DestinationMovedAndMetadataInherited => {
                        "original destination may have moved to another name; staged replacement may have inherited metadata"
                    }
                };
                io::Error::new(
                    self.error.kind(),
                    format!(
                        "{}; replacement may be partial; staged replacement preserved at {}; {documented_state}",
                        self.error,
                        staged.display()
                    ),
                )
            }
        }
    }
}

/// Comparison result for an artifact and an existing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactStatus {
    /// The existing file is byte-identical to the artifact.
    Current,
    /// The existing file differs from the artifact.
    Drifted,
}

/// An immutable UTF-8 artifact with shared hashing, checking, and publication behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextArtifact {
    contents: String,
}

impl TextArtifact {
    /// Construct an artifact from UTF-8 text.
    pub fn new(contents: impl Into<String>) -> Self {
        Self {
            contents: contents.into(),
        }
    }

    /// Return the artifact contents.
    pub fn contents(&self) -> &str {
        &self.contents
    }

    /// Return the artifact contents as bytes.
    pub fn bytes(&self) -> &[u8] {
        self.contents.as_bytes()
    }

    /// Return the artifact size in bytes.
    pub fn len(&self) -> usize {
        self.contents.len()
    }

    /// Return whether the artifact is empty.
    pub fn is_empty(&self) -> bool {
        self.contents.is_empty()
    }

    /// Return the stable content hash used by generation reports.
    pub fn hash(&self) -> String {
        stable_hash(self.bytes())
    }

    /// Compare the artifact to an existing regular file.
    ///
    /// Symbolic links and other non-regular paths are rejected. The opened handle is
    /// revalidated before reading; Unix additionally uses no-follow and nonblocking
    /// open flags so a concurrent path swap cannot redirect or block the check.
    pub fn check(&self, path: impl AsRef<Path>) -> io::Result<ArtifactStatus> {
        let path = path.as_ref();
        let mut file = open_regular_file_for_read(path)?;
        let mut existing = String::new();
        file.read_to_string(&mut existing)?;
        Ok(if existing == self.contents {
            ArtifactStatus::Current
        } else {
            ArtifactStatus::Drifted
        })
    }

    /// Atomically replace a file with this artifact on success.
    ///
    /// The file is staged and synchronized in the destination directory before
    /// replacement. Existing destination permissions are preserved; symbolic links
    /// and other non-regular destinations are rejected. New files are published with a
    /// private mode on Unix; callers can pre-create a file when another final
    /// mode is required. Windows preserves an existing file's ACL and attributes;
    /// its ACL-preserving replacement API has no supported write-through mode,
    /// so only the staged file can be explicitly synchronized there. If that API
    /// reports a documented partial move, the staged replacement is preserved and
    /// its recovery path is included in the returned error. On Unix, the parent
    /// directory is fsynced after a successful replacement on a best-effort
    /// basis: a failure there (as seen on some overlay/network filesystems)
    /// only affects the durability of the directory entry's metadata, not the
    /// file's own contents, so it is logged as a warning rather than returned
    /// as an error.
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        write_atomically(path.as_ref(), self.bytes())
    }
}

impl AsRef<str> for TextArtifact {
    fn as_ref(&self) -> &str {
        self.contents()
    }
}

fn reject_non_regular_path(path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
    if metadata.file_type().is_symlink() {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "artifact path {} must not be a symbolic link destination",
                path.display()
            ),
        ))
    } else if metadata.file_type().is_file() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "artifact path {} exists but is not a regular file",
                path.display()
            ),
        ))
    }
}

#[cfg(unix)]
fn open_regular_file_for_read(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    reject_non_regular_path(path, &std::fs::symlink_metadata(path)?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    reject_non_regular_path(path, &file.metadata()?)?;
    Ok(file)
}

#[cfg(windows)]
fn open_regular_file_for_read(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    reject_non_regular_path(path, &std::fs::symlink_metadata(path)?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    reject_non_regular_path(path, &file.metadata()?)?;
    Ok(file)
}

#[cfg(all(not(unix), not(windows)))]
fn open_regular_file_for_read(path: &Path) -> io::Result<File> {
    reject_non_regular_path(path, &std::fs::symlink_metadata(path)?)?;
    let file = File::open(path)?;
    reject_non_regular_path(path, &file.metadata()?)?;
    Ok(file)
}

/// Canonically formatted Rust source generated from a token stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustArtifact {
    text: TextArtifact,
}

impl RustArtifact {
    /// Parse and canonically format generated Rust tokens.
    ///
    /// Deliberately single-threaded, and it must stay that way. Sharding the crate across
    /// threads was measured and rejected on three independent grounds:
    /// 1. Real targets carry 4-10 top-level items with essentially all mass inside one
    ///    `pub mod`, so a depth-0 split is byte-identical but buys no parallelism at all.
    /// 2. `prettyplease`'s line breaking is depth-sensitive (margin 89, indent 4), so
    ///    formatting a *nested* item standalone and re-indenting it is **not**
    ///    byte-identical -- any signature whose rendered width lands in the band
    ///    `(89 - 4 * depth, 89]` wraps differently in place than it does in isolation.
    /// 3. `proc_macro2::TokenStream` and `syn`'s AST types are `!Send`, so every shard
    ///    boundary would additionally cost a full `String` round-trip.
    pub fn from_tokens(tokens: TokenStream) -> PyBindgenResult<Self> {
        let file = syn::parse2(tokens)?;
        Ok(Self {
            text: TextArtifact::new(prettyplease::unparse(&file)),
        })
    }

    /// Return the formatted Rust source.
    pub fn contents(&self) -> &str {
        self.text.contents()
    }

    /// Return the formatted Rust source as bytes.
    pub fn bytes(&self) -> &[u8] {
        self.text.bytes()
    }

    /// Return the formatted source size in bytes.
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Return whether the formatted source is empty.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Return the stable hash of the formatted source.
    pub fn hash(&self) -> String {
        self.text.hash()
    }

    /// Compare the formatted source to an existing file.
    pub fn check(&self, path: impl AsRef<Path>) -> io::Result<ArtifactStatus> {
        self.text.check(path)
    }

    /// Atomically replace a file with the formatted source.
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        self.text.write(path)
    }
}

impl AsRef<str> for RustArtifact {
    fn as_ref(&self) -> &str {
        self.contents()
    }
}

fn write_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("artifact path {} has no file name", path.display()),
        )
    })?;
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
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "artifact path {} exists but is not a regular file",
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

    let destination_exists = destination_permissions.is_some();
    let (temp_path, mut temp_file) = loop {
        let nonce = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let created_unix_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // Keep the staging component independent of the destination component's
        // length. PID, timestamp, and monotonic nonce make concurrent/process-reuse
        // collisions improbable; `create_new` remains the authoritative guard.
        let temp_path = parent.join(format!(
            ".pyo3-bindgen.{:08x}.{created_unix_nanos:032x}.{nonce:016x}.tmp",
            std::process::id(),
        ));
        match create_staging_file(&temp_path, destination_exists.then_some(path)) {
            Ok(temp_file) => break (temp_path, temp_file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };

    let staged = (|| {
        temp_file.write_all(contents)?;
        temp_file.sync_all()?;
        #[cfg(not(windows))]
        if let Some(permissions) = destination_permissions.as_ref() {
            // Apply the final mode only after all bytes are staged. This keeps
            // partial contents private and avoids writes clearing special bits.
            std::fs::set_permissions(&temp_path, permissions.clone())?;
            temp_file.sync_all()?;
        }
        Ok::<(), io::Error>(())
    })();
    if let Err(err) = staged {
        drop(temp_file);
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }
    drop(temp_file);

    if let Err(failure) = replace_file(&temp_path, path, destination_exists) {
        return Err(failure.finish(&temp_path));
    }
    // The rename above already durably published `contents` at `path`; only the
    // directory entry's own metadata-sync remains. Some overlay/network
    // filesystems reject fsync on a directory fd (e.g. `EINVAL`/`EPERM`/
    // `ENOSYS`) even though the rename itself succeeded. Treat that as
    // best-effort: propagating it as this function's `Err` would make callers
    // believe the write never happened, when the destination already holds the
    // new bytes.
    if let Err(err) = sync_parent_directory(parent) {
        eprintln!(
            "WARN: fsync of parent directory {} failed after {} was already durably replaced \
             (directory-entry metadata sync only, file contents are unaffected): {err}",
            parent.display(),
            path.display()
        );
    }
    Ok(())
}

#[cfg(unix)]
fn create_staging_file(path: &Path, _destination: Option<&Path>) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(all(not(unix), not(windows)))]
fn create_staging_file(path: &Path, _destination: Option<&Path>) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(windows)]
fn create_staging_file(path: &Path, destination: Option<&Path>) -> io::Result<File> {
    use std::{mem::size_of, os::windows::io::FromRawHandle, ptr};
    use windows_sys::Win32::{
        Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL},
    };

    let mut security_descriptor = destination.map(windows_dacl).transpose()?.flatten();
    let mut security_attributes =
        security_descriptor
            .as_mut()
            .map(|descriptor| SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.as_mut_ptr().cast(),
                bInheritHandle: 0,
            });
    let security_attributes = security_attributes
        .as_mut()
        .map_or(ptr::null(), |attributes| attributes as *const _);
    let path = windows_path(path)?;
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            0,
            security_attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_handle(handle.cast()) })
    }
}

#[cfg(windows)]
fn windows_dacl(path: &Path) -> io::Result<Option<Vec<usize>>> {
    use std::{mem::size_of, ptr};
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED},
        Security::{GetFileSecurityW, DACL_SECURITY_INFORMATION},
    };

    let path = windows_path(path)?;
    let mut bytes_needed = 0;
    unsafe {
        GetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            0,
            &mut bytes_needed,
        )
    };
    let size = size_of::<usize>();
    if bytes_needed == 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(code)
                if code == ERROR_INVALID_FUNCTION as i32 || code == ERROR_NOT_SUPPORTED as i32 =>
            {
                Ok(None)
            }
            _ => Err(error),
        };
    }

    let mut descriptor = vec![0usize; (bytes_needed as usize).div_ceil(size)];
    let loaded = unsafe {
        GetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
            bytes_needed,
            &mut bytes_needed,
        )
    };
    if loaded == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(Some(descriptor))
    }
}

#[cfg(not(windows))]
fn replace_file(
    staged: &Path,
    destination: &Path,
    _destination_exists: bool,
) -> Result<(), ReplaceFailure> {
    std::fs::rename(staged, destination).map_err(ReplaceFailure::unchanged)
}

#[cfg(windows)]
fn replace_file(
    staged: &Path,
    destination: &Path,
    destination_exists: bool,
) -> Result<(), ReplaceFailure> {
    use std::ptr;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, ReplaceFileW, MOVEFILE_WRITE_THROUGH,
    };

    let staged = windows_path(staged).map_err(ReplaceFailure::unchanged)?;
    let destination = windows_path(destination).map_err(ReplaceFailure::unchanged)?;
    let replaced = unsafe {
        if destination_exists {
            // ReplaceFileW preserves ACLs and other destination attributes, but
            // its documented WRITE_THROUGH flag is unsupported. The staged file
            // has already been synchronized above.
            ReplaceFileW(
                destination.as_ptr(),
                staged.as_ptr(),
                ptr::null(),
                0,
                ptr::null(),
                ptr::null(),
            )
        } else {
            MoveFileExW(
                staged.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        }
    };
    if replaced == 0 {
        let error = io::Error::last_os_error();
        Err(if destination_exists {
            ReplaceFailure::from_windows_error(error)
        } else {
            ReplaceFailure::unchanged(error)
        })
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn windows_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    let mut encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if encoded.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows artifact paths must not contain NUL code units",
        ));
    }
    encoded.push(0);
    Ok(encoded)
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    std::fs::File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::windows_path;
    use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf};

    #[test]
    fn windows_path_rejects_an_interior_nul() {
        let path = PathBuf::from(OsString::from_wide(&[
            b'b' as u16,
            b'e' as u16,
            0,
            b'y' as u16,
            b'o' as u16,
            b'n' as u16,
            b'd' as u16,
        ]));

        let error = windows_path(&path).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[cfg(test)]
mod replace_failure_tests {
    use super::ReplaceFailure;
    use std::{io, path::PathBuf};

    fn staged_file(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_replace_failure_{name}_{}_{}",
            std::process::id(),
            super::TEMP_FILE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let staged = directory.join("replacement.tmp");
        std::fs::write(&staged, b"replacement bytes").unwrap();
        staged
    }

    #[test]
    fn unable_to_move_replacement_preserves_staging_and_reports_absent_destination() {
        let staged = staged_file("partial_1176");

        let error =
            ReplaceFailure::from_windows_error(io::Error::from_raw_os_error(1176)).finish(&staged);

        assert_eq!(std::fs::read(&staged).unwrap(), b"replacement bytes");
        assert!(error.to_string().contains("staged replacement preserved"));
        assert!(error.to_string().contains(&staged.display().to_string()));
        assert!(error.to_string().contains("destination may be absent"));
        assert!(!error.to_string().contains("inherited metadata"));
        let _ = std::fs::remove_dir_all(staged.parent().unwrap());
    }

    #[test]
    fn unable_to_move_replacement_2_reports_moved_destination_and_inherited_metadata() {
        let staged = staged_file("partial_1177");

        let error =
            ReplaceFailure::from_windows_error(io::Error::from_raw_os_error(1177)).finish(&staged);

        assert_eq!(std::fs::read(&staged).unwrap(), b"replacement bytes");
        assert!(error.to_string().contains("staged replacement preserved"));
        assert!(error.to_string().contains(&staged.display().to_string()));
        assert!(error
            .to_string()
            .contains("original destination may have moved"));
        assert!(error.to_string().contains("inherited metadata"));
        assert!(!error.to_string().contains("destination may be absent"));
        let _ = std::fs::remove_dir_all(staged.parent().unwrap());
    }

    #[test]
    fn clean_windows_replace_failure_removes_staged_replacement() {
        let staged = staged_file("clean");

        let error =
            ReplaceFailure::from_windows_error(io::Error::from_raw_os_error(1175)).finish(&staged);

        assert!(!staged.exists());
        assert_eq!(error.raw_os_error(), Some(1175));
        let _ = std::fs::remove_dir_all(staged.parent().unwrap());
    }
}
