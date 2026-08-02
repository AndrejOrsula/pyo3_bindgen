use crate::artifacts::{artifact_identity_key, existing_file_identity, ArtifactPath};
use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) static LOCK_OWNER_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) struct ArtifactLockSet {
    _locks: Vec<ArtifactLock>,
}

impl ArtifactLockSet {
    pub(crate) fn acquire(
        output: Option<&ArtifactPath>,
        report: Option<&ArtifactPath>,
    ) -> Result<Self, String> {
        let span = tracing::debug_span!(
            "pyo3_bindgen.cli.artifact_locks",
            requested_paths = usize::from(output.is_some()) + usize::from(report.is_some()),
        );
        let _entered = span.enter();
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
        tracing::debug!(locks = locks.len(), "artifact lock set acquired");
        Ok(Self { _locks: locks })
    }
}

pub(crate) fn artifact_lock_keys(path: &ArtifactPath) -> Result<Vec<Vec<u8>>, String> {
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
    pub(crate) fn acquire(identity: &Path, identity_key: &[u8]) -> Result<Self, String> {
        let span = tracing::debug_span!(
            "pyo3_bindgen.cli.artifact_lock",
            identity = %identity.display(),
        );
        let _entered = span.enter();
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
                let message = format!(
                    "artifact {} is locked by active process {process} ({})",
                    identity.display(),
                    path.display()
                );
                tracing::warn!(
                    lock_path = %path.display(),
                    error = %err,
                    "artifact lock contention"
                );
                message
            } else {
                let message = format!("Failed to acquire artifact lock {}: {err}", path.display());
                tracing::error!(
                    lock_path = %path.display(),
                    error = %err,
                    "artifact lock acquisition failed"
                );
                message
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
        tracing::debug!(lock_path = %path.display(), "artifact lock acquired");
        Ok(Self { _file: file })
    }
}

pub(crate) fn artifact_lock_path(identity_key: &[u8]) -> Result<PathBuf, String> {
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
pub(crate) fn open_artifact_lock(path: &Path) -> io::Result<File> {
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
pub(crate) fn open_artifact_lock(path: &Path) -> io::Result<File> {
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
pub(crate) fn open_artifact_lock(_path: &Path) -> io::Result<File> {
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
