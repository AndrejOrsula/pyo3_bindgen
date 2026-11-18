//! Ordered publication lock acquisition and safe retirement of stale inode locks.

use super::identity::{self, ArtifactPaths};
use super::locking::{self, ArtifactLock, FILE_LOCK_KEY_TAG};
#[cfg(unix)]
use std::fs;
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::process;

/// Ordered cross-process locks for a complete output/report write set.
#[doc(hidden)]
#[derive(Debug)]
pub struct ArtifactLockSet {
    // Field order releases the locks before the filesystem objects can be recycled.
    #[cfg_attr(
        not(any(unix, windows)),
        expect(
            dead_code,
            reason = "Held only for release on drop outside Unix and Windows"
        )
    )]
    locks: Vec<ArtifactLock>,
    #[cfg_attr(
        not(any(unix, windows)),
        expect(
            dead_code,
            reason = "Held only to pin identities outside Unix and Windows"
        )
    )]
    identity_references: Vec<File>,
    /// `(lock index, identity reference index)` for each inode-derived lock: the lock file is
    /// obsolete once that pinned target inode has no remaining directory entry.
    #[cfg_attr(
        not(any(unix, windows)),
        expect(
            dead_code,
            reason = "Obsolete inode lock files are retired only on Unix and Windows"
        )
    )]
    inode_locks: Vec<(usize, usize)>,
}

impl ArtifactLockSet {
    pub(super) fn acquire(paths: &ArtifactPaths) -> Result<Self, String> {
        let requested_targets = usize::from(paths.output.is_some())
            + usize::from(paths.report.is_some())
            + usize::from(paths.analysis.is_some())
            + usize::from(paths.semantic.is_some());
        let span =
            tracing::debug_span!("pyo3_bindgen.publication.artifact_locks", requested_targets,);
        let _entered = span.enter();
        let mut identities = Vec::new();
        let mut references = Vec::new();
        let paths = [
            paths.output.as_ref(),
            paths.report.as_ref(),
            paths.analysis.as_ref(),
            paths.semantic.as_ref(),
        ]
        .into_iter()
        .flatten();
        for path in paths {
            // Retained references pin each identity for the session's lifetime so it cannot
            // be reused. Remember which reference pins the target itself.
            let target = path.resolved();
            let mut target_reference = None;
            let keys = locking::artifact_lock_keys_with(path, |candidate| {
                let before = references.len();
                let identity = identity::retained_lock_identity(candidate, &mut references)?;
                if candidate == target && references.len() > before {
                    target_reference = Some(before);
                }
                Ok(identity)
            })?;
            identities.extend(keys.into_iter().map(|key| {
                let reference = target_reference.filter(|_| key.starts_with(FILE_LOCK_KEY_TAG));
                (key, target.to_owned(), reference)
            }));
        }
        identities.sort_by(|(left, ..), (right, ..)| left.cmp(right));
        identities.dedup_by(|(left, ..), (right, ..)| left == right);

        let mut locks = Vec::with_capacity(identities.len());
        let mut inode_locks = Vec::new();
        for (key, identity, reference) in identities {
            if let Some(reference) = reference {
                inode_locks.push((locks.len(), reference));
            }
            locks.push(ArtifactLock::acquire(&identity, &key)?);
        }
        tracing::debug!(
            requested_targets,
            lock_count = locks.len(),
            "artifact lock set acquired"
        );
        Ok(Self {
            locks,
            identity_references: references,
            inode_locks,
        })
    }
}

/// Retire the lock files of target inodes that no longer exist, then release every lock.
///
/// A replaced inode whose pinned reference now reports zero links has no directory entry
/// left, and an unlinked inode cannot gain a new one, so no current or future target has
/// its identity while our reference pins it against reuse. Its lock file is removed while
/// the lock is still held; nothing else runs before release. Another process that opened
/// the old lock file just before the unlink either fails its non-blocking lock now, or
/// later locks an orphaned file for an identity that no live target has, while its path and
/// directory-entry locks still exclude every writer of its target. An inode that keeps
/// another link keeps its lock file for the aliases. In steady state each live target
/// therefore has at most one inode lock file.
#[cfg(unix)]
impl Drop for ArtifactLockSet {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;

        for &(lock, reference) in &self.inode_locks {
            let (Some(lock), Some(reference)) = (
                self.locks.get(lock),
                self.identity_references.get(reference),
            ) else {
                continue;
            };
            if lock.owner_pid != process::id()
                || !reference
                    .metadata()
                    .is_ok_and(|metadata| metadata.nlink() == 0)
            {
                continue;
            }
            if let Err(error) = fs::remove_file(&lock.path) {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(
                        error_kind = ?error.kind(),
                        "could not remove obsolete artifact lock file"
                    );
                }
            }
        }
    }
}

// Windows keeps the target identity pinned until after every lock handle is closed.
// A delete-pending flag alone is insufficient: another hard-link alias may still exist.
#[cfg(windows)]
impl Drop for ArtifactLockSet {
    fn drop(&mut self) {
        for &(lock, reference) in &self.inode_locks {
            let (Some(lock), Some(reference)) = (
                self.locks.get(lock),
                self.identity_references.get(reference),
            ) else {
                continue;
            };
            let result = windows_target_has_no_links(reference).and_then(|unlinked| {
                if unlinked {
                    retire_windows_artifact_lock(&lock.file)
                } else {
                    Ok(())
                }
            });
            if let Err(error) = result {
                tracing::warn!(
                    error_kind = ?error.kind(),
                    os_error = ?error.raw_os_error(),
                    "could not retire obsolete artifact lock file"
                );
            }
        }
    }
}

#[cfg(windows)]
fn windows_target_has_no_links(file: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };

    let mut information = FILE_STANDARD_INFO::default();
    if unsafe {
        // SAFETY: the borrowed handle remains live and the aligned output buffer has
        // exactly the size required by FileStandardInfo. Check success before reading it.
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut information).cast(),
            u32::try_from(size_of::<FILE_STANDARD_INFO>())
                .expect("Win32 structure sizes fit in u32"),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(information.NumberOfLinks == 0)
}

#[cfg(windows)]
pub(super) fn retire_windows_artifact_lock(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL,
        ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        FILE_DISPOSITION_INFO_EX, FileDispositionInfoEx, SetFileInformationByHandle,
    };

    let information = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    if unsafe {
        // SAFETY: this live lock handle has DELETE access. The initialized buffer
        // matches FileDispositionInfoEx and remains valid for the synchronous call.
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const information).cast(),
            u32::try_from(size_of::<FILE_DISPOSITION_INFO_EX>())
                .expect("Win32 structure sizes fit in u32"),
        )
    } != 0
    {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !error.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_CALL_NOT_IMPLEMENTED
                | ERROR_INVALID_FUNCTION
                | ERROR_INVALID_LEVEL
                | ERROR_INVALID_PARAMETER
                | ERROR_NOT_SUPPORTED
        )
    }) {
        return Err(error);
    }
    windows_delete_lock_on_close(file)
}

#[cfg(windows)]
pub(super) fn windows_delete_lock_on_close(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    let information = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        // SAFETY: the live borrowed lock handle has DELETE access and the buffer and
        // size match FileDispositionInfo. No ownership transfers; check the BOOL result.
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const information).cast(),
            u32::try_from(size_of::<FILE_DISPOSITION_INFO>())
                .expect("Win32 structure sizes fit in u32"),
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
