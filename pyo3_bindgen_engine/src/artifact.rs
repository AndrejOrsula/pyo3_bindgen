//! Canonical formatting, comparison, and durable publication of generated artifacts.

use crate::{stable_hash, PyBindgenResult};
use proc_macro2::TokenStream;
#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    /// Compare the artifact to an existing file.
    pub fn check(&self, path: impl AsRef<Path>) -> io::Result<ArtifactStatus> {
        let existing = std::fs::read_to_string(path)?;
        Ok(if existing == self.contents {
            ArtifactStatus::Current
        } else {
            ArtifactStatus::Drifted
        })
    }

    /// Atomically replace a file with this artifact.
    ///
    /// The file is staged and synchronized in the destination directory before
    /// replacement. Existing destination permissions are preserved, and a final
    /// symbolic-link destination is rejected. New files are published with a
    /// private mode on Unix; callers can pre-create a file when another final
    /// mode is required. Windows preserves an existing file's ACL and attributes;
    /// its ACL-preserving replacement API has no supported write-through mode,
    /// so only the staged file can be explicitly synchronized there.
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        write_atomically(path.as_ref(), self.bytes())
    }
}

impl AsRef<str> for TextArtifact {
    fn as_ref(&self) -> &str {
        self.contents()
    }
}

/// Canonically formatted Rust source generated from a token stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustArtifact {
    text: TextArtifact,
}

impl RustArtifact {
    /// Parse and canonically format generated Rust tokens.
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
    let destination_exists = destination_permissions.is_some();
    let (temp_path, mut temp_file) = loop {
        let nonce = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(
            ".{}.{}.{}.tmp",
            file_name.to_string_lossy(),
            std::process::id(),
            nonce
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

    if let Err(err) = replace_file(&temp_path, path, destination_exists) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }
    sync_parent_directory(parent)?;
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
fn replace_file(staged: &Path, destination: &Path, _destination_exists: bool) -> io::Result<()> {
    std::fs::rename(staged, destination)
}

#[cfg(windows)]
fn replace_file(staged: &Path, destination: &Path, destination_exists: bool) -> io::Result<()> {
    use std::ptr;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, ReplaceFileW, MOVEFILE_WRITE_THROUGH,
    };

    let staged = windows_path(staged)?;
    let destination = windows_path(destination)?;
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
        Err(io::Error::last_os_error())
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
