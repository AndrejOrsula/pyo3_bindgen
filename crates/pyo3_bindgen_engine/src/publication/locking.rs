//! Platform lock keys, lock files, and cross-process locking mechanics.

use super::identity::{ArtifactPath, artifact_identity_key, existing_file_identity};
use std::fs::File;
use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[doc(hidden)]
pub static LOCK_OWNER_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unix_time_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
}

#[doc(hidden)]
fn artifact_lock_keys_inner(path: &ArtifactPath) -> Result<Vec<Vec<u8>>, String> {
    artifact_lock_keys_with(path, existing_file_identity)
}

pub(super) fn artifact_lock_keys_with(
    path: &ArtifactPath,
    mut identity: impl FnMut(&Path) -> Result<Option<Vec<u8>>, String>,
) -> Result<Vec<Vec<u8>>, String> {
    fn tagged_key(tag: &[u8], parts: &[&[u8]]) -> Vec<u8> {
        let mut key = tag.to_vec();
        for part in parts {
            key.extend_from_slice(&(part.len() as u64).to_le_bytes());
            key.extend_from_slice(part);
        }
        key
    }

    let mut keys = vec![tagged_key(b"path\0", &[&path.identity_key])];
    // The inode-derived key makes hard-link aliases exclude each other, including an alias
    // created after another session computed its keys. On Unix and Windows, `ArtifactLockSet::drop`
    // removes the lock files of replaced inodes, which keeps their number bounded.
    if let Some(file_identity) = identity(path.resolved())? {
        keys.push(tagged_key(FILE_LOCK_KEY_TAG, &[&file_identity]));
    }
    if let (Some(parent), Some(file_name)) = (path.resolved().parent(), path.resolved().file_name())
    {
        if let Some(parent_identity) = identity(parent)? {
            let final_component_key = artifact_identity_key(Path::new(file_name))?;
            keys.push(tagged_key(
                b"directory-entry\0",
                &[&parent_identity, &final_component_key],
            ));
        }
    }
    Ok(keys)
}

/// Tag of the lock key derived from a target's file (inode) identity.
pub(super) const FILE_LOCK_KEY_TAG: &[u8] = b"file\0";

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn artifact_lock_keys(path: &ArtifactPath) -> Result<Vec<Vec<u8>>, String> {
    artifact_lock_keys_inner(path)
}

#[derive(Debug)]
pub(super) struct ArtifactLock {
    pub(super) file: File,
    #[cfg(unix)]
    pub(super) owner_pid: u32,
    #[cfg(unix)]
    pub(super) path: PathBuf,
}

#[cfg(unix)]
impl Drop for ArtifactLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        // A child may inherit this guard across fork. Only its acquiring process
        // may unlock the shared open file description; child drop just closes it.
        if self.owner_pid != std::process::id() {
            return;
        }
        loop {
            if unsafe {
                // SAFETY: this guard still owns the live descriptor. LOCK_UN is
                // a valid non-owning operation, and its return value is checked.
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN)
            } == 0
            {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            tracing::warn!(
                error_kind = ?error.kind(),
                os_error = ?error.raw_os_error(),
                "artifact lock release failed"
            );
            break;
        }
        // Explicit unlock prevents fork/exec duplicates from extending this
        // session's lock lifetime. File drop still closes our own descriptor.
    }
}

impl ArtifactLock {
    pub(super) fn acquire(identity: &Path, identity_key: &[u8]) -> Result<Self, String> {
        use std::io::{Seek, Write};

        let started = std::time::Instant::now();
        let span = tracing::debug_span!("pyo3_bindgen.publication.artifact_lock");
        let _entered = span.enter();
        let path = artifact_lock_path_inner(identity_key)?;
        let owner_pid = std::process::id();
        let owner = format!(
            "pid={}\ncreated_unix_ms={}\ntoken={}\nidentity={}\n",
            owner_pid,
            unix_time_millis(),
            LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
            identity.display()
        );

        let file = open_artifact_lock_inner(&path).map_err(|err| {
            if lock_is_contended(&err) {
                let process = lock_owner_pid(&path)
                    .map_or_else(|| "with unknown owner".to_owned(), |pid| pid.to_string());
                let message = format!(
                    "artifact {} is locked by active process {process} ({})",
                    identity.display(),
                    path.display()
                );
                tracing::warn!(
                    path_hash = %crate::stable_hash(path.as_os_str().as_encoded_bytes()),
                    contended = true,
                    acquisition_ms = started.elapsed().as_millis(),
                    result = "contended",
                    "artifact lock contention"
                );
                message
            } else {
                let message = format!("Failed to acquire artifact lock {}: {err}", path.display());
                tracing::error!(
                    path_hash = %crate::stable_hash(path.as_os_str().as_encoded_bytes()),
                    contended = false,
                    acquisition_ms = started.elapsed().as_millis(),
                    result = "failed",
                    "artifact lock acquisition failed"
                );
                message
            }
        })?;
        // Own release before writing metadata: those operations can also fail.
        let mut lock = Self {
            file,
            #[cfg(unix)]
            owner_pid,
            #[cfg(unix)]
            path: path.clone(),
        };
        let file = &mut lock.file;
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
        tracing::debug!(
            path_hash = %crate::stable_hash(path.as_os_str().as_encoded_bytes()),
            contended = false,
            acquisition_ms = started.elapsed().as_millis(),
            result = "acquired",
            "artifact lock acquired"
        );
        Ok(lock)
    }
}

#[doc(hidden)]
fn artifact_lock_path_inner(identity_key: &[u8]) -> Result<PathBuf, String> {
    let directory = artifact_lock_directory()?;
    create_artifact_lock_directory(&directory).map_err(|err| {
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

    let hash = crate::stable_hash(identity_key);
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
pub(super) fn create_artifact_lock_directory(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
}

#[cfg(not(unix))]
fn create_artifact_lock_directory(directory: &Path) -> io::Result<()> {
    std::fs::create_dir_all(directory)
}

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn artifact_lock_path(identity_key: &[u8]) -> Result<PathBuf, String> {
    artifact_lock_path_inner(identity_key)
}

/// Per-user, per-host lock root: a private `$XDG_RUNTIME_DIR`, else the user cache directory.
///
/// Never a shared world-writable directory such as `/tmp`, where another user could squat
/// the root and separate `/tmp` namespaces would silently stop excluding each other.
#[cfg(unix)]
pub(super) fn artifact_lock_directory() -> Result<PathBuf, String> {
    let effective_uid = unsafe {
        // SAFETY: `geteuid` has no pointer, ownership, or lifetime
        // preconditions, and this libc binding matches the Unix ABI.
        libc::geteuid()
    };
    artifact_lock_directory_from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .as_deref()
            .map(Path::new),
        std::env::var_os("XDG_CACHE_HOME").as_deref().map(Path::new),
        std::env::var_os("HOME").as_deref().map(Path::new),
        effective_uid,
    )
}

#[cfg(unix)]
pub(super) fn artifact_lock_directory_from(
    runtime_directory: Option<&Path>,
    cache_directory: Option<&Path>,
    home_directory: Option<&Path>,
    effective_uid: u32,
) -> Result<PathBuf, String> {
    if let Some(runtime_directory) = runtime_directory
        .filter(|path| path.is_absolute() && private_runtime_directory(path, effective_uid))
    {
        return Ok(runtime_directory
            .join(LOCK_ROOT_NAME)
            .join("artifact-locks"));
    }
    let cache_directory = cache_directory
        .filter(|path| path.is_absolute())
        .map(Path::to_owned)
        .or_else(|| {
            home_directory
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".cache"))
        })
        .ok_or_else(|| "Failed to resolve a per-user artifact lock cache directory".to_owned())?;
    Ok(cache_directory.join(LOCK_ROOT_NAME).join("artifact-locks"))
}

/// Application directory under the lock root; `secure_lock_directory` also checks it.
#[cfg(unix)]
const LOCK_ROOT_NAME: &str = "pyo3-bindgen";

#[cfg(unix)]
fn private_runtime_directory(directory: &Path, effective_uid: u32) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    std::fs::symlink_metadata(directory).is_ok_and(|metadata| {
        metadata.file_type().is_dir()
            && metadata.uid() == effective_uid
            && metadata.permissions().mode() & 0o7777 == 0o700
    })
}

#[cfg(not(any(unix, windows)))]
pub(super) fn artifact_lock_directory() -> Result<PathBuf, String> {
    Err("artifact locking is supported only on Unix and Windows".to_owned())
}

/// Require the lock directory and its application parent to be real directories owned by the
/// effective user, tightening either to mode `0700` when group or other bits are present.
#[cfg(unix)]
pub(super) fn secure_lock_directory(directory: &Path) -> Result<(), String> {
    if let Some(application) = directory
        .parent()
        .filter(|parent| parent.file_name() == Some(std::ffi::OsStr::new(LOCK_ROOT_NAME)))
    {
        secure_private_directory(application)?;
    }
    secure_private_directory(directory)
}

#[cfg(unix)]
fn secure_private_directory(directory: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let effective_uid = unsafe {
        // SAFETY: `geteuid` has no pointer, ownership, or lifetime
        // preconditions, and this libc binding matches the Unix ABI.
        libc::geteuid()
    };
    let metadata = std::fs::symlink_metadata(directory).map_err(|err| {
        format!(
            "Failed to inspect artifact lock directory {}: {err}",
            directory.display()
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "artifact lock directory {} must not be a symbolic link",
            directory.display()
        ));
    }
    if !metadata.file_type().is_dir() {
        return Err(format!(
            "artifact lock directory {} is not a directory",
            directory.display()
        ));
    }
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

#[cfg(not(any(unix, windows)))]
pub(super) fn secure_lock_directory(_directory: &Path) -> Result<(), String> {
    Ok(())
}

pub(super) fn lock_owner_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("pid="))?
        .parse()
        .ok()
}

#[cfg(windows)]
pub(super) fn artifact_lock_directory() -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::{ptr, slice};
    use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

    struct ComInitialization {
        must_uninitialize: bool,
    }

    impl ComInitialization {
        fn initialize() -> Result<Self, String> {
            let status = unsafe {
                // SAFETY: the reserved pointer is null as required, and
                // `COINIT_APARTMENTTHREADED` is a valid single concurrency
                // model. The HRESULT is matched below so only successful
                // initializations are later balanced.
                CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32)
            };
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
                unsafe {
                    // SAFETY: `must_uninitialize` is set only after this
                    // thread's `CoInitializeEx` returned S_OK or S_FALSE, so
                    // this synchronously dropped guard balances that success
                    // on the same thread.
                    CoUninitialize();
                };
            }
        }
    }

    let _com = ComInitialization::initialize()?;
    let mut raw_path = ptr::null_mut();
    let status = unsafe {
        // SAFETY: the static `FOLDERID_LocalAppData` reference is valid, flags
        // are zero, and the null token requests the current user. `raw_path`
        // is a valid writable out-pointer initialized to null. The API's
        // HRESULT is checked before dereferencing the result, and its task
        // memory is freed below before normal control flow returns.
        SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            0,
            ptr::null_mut(),
            &raw mut raw_path,
        )
    };
    let result = if status != S_OK {
        Err(format!(
            "Failed to resolve the per-user LocalAppData lock root (HRESULT {:#010x})",
            status as u32
        ))
    } else if raw_path.is_null() {
        Err("Windows returned an empty LocalAppData lock root".to_owned())
    } else {
        let len = unsafe {
            // SAFETY: successful `SHGetKnownFolderPath` returns a non-null,
            // null-terminated UTF-16 string in one task-memory allocation.
            // Each `add` stays within that allocation until its documented
            // terminator, and the raw pointer does not escape this scan.
            let mut len = 0usize;
            while *raw_path.add(len) != 0 {
                len += 1;
            }
            len
        };
        let path = unsafe {
            // SAFETY: `raw_path` is non-null and points to `len` initialized,
            // aligned UTF-16 code units in the single allocation returned by
            // the API; `len` excludes the terminator. `from_wide` copies the
            // slice before `CoTaskMemFree` below invalidates that allocation.
            slice::from_raw_parts(raw_path, len)
        };
        Ok(PathBuf::from(OsString::from_wide(path))
            .join("pyo3-bindgen")
            .join("artifact-locks"))
    };
    unsafe {
        // SAFETY: `raw_path` is either still null or the task-memory pointer
        // supplied by `SHGetKnownFolderPath`, whose contract requires
        // `CoTaskMemFree` even when that call fails. The borrowed path was
        // copied before this sole cleanup call.
        CoTaskMemFree(raw_path.cast());
    };
    result
}

#[cfg(windows)]
pub(super) fn secure_lock_directory(directory: &Path) -> Result<(), String> {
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

#[cfg(unix)]
pub(super) fn open_artifact_lock_inner(path: &Path) -> io::Result<File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    if unsafe {
        // SAFETY: `file` is an open, live `File`; its raw descriptor remains
        // valid for this non-owning call. The operation combines the valid
        // `LOCK_EX` and `LOCK_NB` flags, and the return value is checked before
        // reporting `last_os_error` below.
        libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)
    } == 0
    {
        Ok(file)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(super) fn open_artifact_lock_inner(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
    };

    // Attribute-only references may outlive a retiring holder. With the legacy
    // disposition API, the name stays delete-pending until their last close. Bound
    // retries so real ACL failures and indefinitely retained handles cannot hang.
    for attempt in 0..32 {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .create(true)
            .truncate(false)
            // Keep read/write exclusion: a waiter cannot open the old file for I/O.
            .share_mode(FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path);
        match opened {
            Ok(file) => {
                if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "artifact lock files must not be Windows reparse points",
                    ));
                }
                // A deletion/rename can race the open because deletion is shared.
                // Never accept a handle to an orphan while its name has a new holder.
                if windows_lock_matches_path(&file, path)? {
                    return Ok(file);
                }
            }
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                if attempt == 31 {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        if attempt != 31 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    Err(io::Error::other(
        "artifact lock path kept changing identity during acquisition",
    ))
}

#[cfg(windows)]
pub(super) fn windows_lock_matches_path(file: &File, path: &Path) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    let current = match super::identity::open_identity_reference(path) {
        Ok(current) => current,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let opened_identity =
        super::identity::opened_file_identity(file, path).map_err(io::Error::other)?;
    let current_identity =
        super::identity::opened_file_identity(&current, path).map_err(io::Error::other)?;
    Ok(opened_identity == current_identity)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn open_artifact_lock_inner(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "artifact locking is supported only on Unix and Windows",
    ))
}

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn open_artifact_lock(path: &Path) -> io::Result<File> {
    open_artifact_lock_inner(path)
}

#[cfg(unix)]
pub(super) fn lock_is_contended(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
}

#[cfg(windows)]
pub(super) fn lock_is_contended(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn lock_is_contended(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists
}
