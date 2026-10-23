//! Canonical formatting, comparison, atomic publication, and durability reporting.
//!
//! [`TextArtifact`] and [`RustArtifact`] expose direct, single-artifact operations. Their writers
//! provide regular-file/symbolic-link safeguards and staged atomic replacement. The detailed
//! writer exposes the platform durability result; ordinary `write` reports a Unix
//! parent-directory synchronization failure after replacement but treats `PlatformUnsupported`
//! as success. The direct APIs intentionally do not provide the command-facing Windows policy
//! for namespaces, reserved DOS device names, drive-relative paths, or trailing-dot/space
//! components. Generic checks such as a missing final name and embedded NUL code units still
//! apply. Callers that require the stricter policy should use the CLI or `Codegen::build`
//! publication path.

mod value;

use std::fs::OpenOptions;
use std::{
    fmt,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static INJECT_PARENT_DIRECTORY_SYNC_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static INJECT_UNSUPPORTED_DIRECTORY_SYNC: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static INJECT_STAGED_PATH_SUBSTITUTION: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static INJECT_STAGING_UNWIND: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static INJECT_STAGING_ABORT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static DIRECTORY_SYNC_TRACE: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

// Win32 `ReplaceFileW` partial-transition errors. Keep the documented numeric
// values available to host tests even when `windows-sys` is not a host dependency.
#[cfg(any(test, windows))]
const ERROR_UNABLE_TO_MOVE_REPLACEMENT: i32 = 1176;
#[cfg(any(test, windows))]
const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

/// Durability status for an atomically published artifact.
#[doc(hidden)]
#[derive(Debug)]
pub enum ArtifactDurability {
    /// The destination replacement and parent-directory synchronization succeeded.
    DirectorySynchronized,
    /// This platform has no supported parent-directory synchronization operation.
    PlatformUnsupported,
    /// The destination replacement succeeded, but parent-directory synchronization failed.
    DirectorySyncFailed(io::Error),
}

/// Receipt returned after an artifact has been atomically published.
#[doc(hidden)]
#[derive(Debug)]
pub struct ArtifactWriteReceipt {
    /// Durability status for the published destination.
    pub durability: ArtifactDurability,
}

/// Typed failure from detailed artifact publication.
#[doc(hidden)]
#[derive(Debug)]
pub enum ArtifactWriteFailure {
    /// The destination was not published.
    NotPublished(io::Error),
    /// Publication may have happened; the staged file is retained for recovery.
    PossiblyPublished {
        /// The replacement error, including recovery context.
        error: io::Error,
        /// Path of the retained staged replacement.
        staged_path: PathBuf,
    },
}

impl ArtifactWriteFailure {
    fn into_io_error(self) -> io::Error {
        match self {
            Self::NotPublished(error) | Self::PossiblyPublished { error, .. } => error,
        }
    }
}

impl From<io::Error> for ArtifactWriteFailure {
    fn from(error: io::Error) -> Self {
        Self::NotPublished(error)
    }
}

impl fmt::Display for ArtifactWriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPublished(error) | Self::PossiblyPublished { error, .. } => {
                error.fmt(formatter)
            }
        }
    }
}

impl std::error::Error for ArtifactWriteFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotPublished(error) | Self::PossiblyPublished { error, .. } => Some(error),
        }
    }
}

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

    fn into_failure(self, staged: &Path) -> ArtifactWriteFailure {
        match self.staged_file {
            StagedFileState::Unchanged => {
                ArtifactWriteFailure::NotPublished(discard_staged(self.error, staged))
            }
            #[cfg(any(test, windows))]
            StagedFileState::ReplacementPreserved(partial_state) => {
                ArtifactWriteFailure::PossiblyPublished {
                    error: partial_replacement_error(self.error, staged, partial_state),
                    staged_path: staged.to_path_buf(),
                }
            }
        }
    }

    #[cfg(test)]
    fn finish(self, staged: &Path) -> io::Error {
        self.into_failure(staged).into_io_error()
    }
}

/// Removes an unpublished staging file. A failed removal is appended to the primary
/// error, which keeps its kind and stays the error source; an absent file is clean.
fn discard_staged(error: io::Error, staged: &Path) -> io::Error {
    match std::fs::remove_file(staged) {
        Err(cleanup) if cleanup.kind() != io::ErrorKind::NotFound => io::Error::new(
            error.kind(),
            StagingCleanupFailed {
                primary: error,
                staged: staged.to_path_buf(),
                cleanup,
            },
        ),
        Ok(()) | Err(_) => error,
    }
}

/// Removes a staging file on unwind or any early return that does not disarm it.
///
/// Explicit failure paths disarm the guard and choose between removal and preservation;
/// a `SIGKILL` can still leave the uniquely named staging file behind.
#[derive(Debug)]
struct StagingGuard {
    path: PathBuf,
    file: Option<File>,
    armed: bool,
}

impl StagingGuard {
    fn new(path: PathBuf, file: File) -> Self {
        Self {
            path,
            file: Some(file),
            armed: true,
        }
    }

    fn file(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("staging file handle is already closed"))
    }

    /// Close the handle before replacement; Windows cannot replace an open file.
    fn close_file(&mut self) {
        self.file.take();
    }

    /// Leave the path in place: it was published, retained for recovery, or is not ours.
    fn disarm(&mut self) {
        self.armed = false;
    }

    fn discard(&mut self, error: io::Error) -> io::Error {
        self.close_file();
        self.disarm();
        discard_staged(error, &self.path)
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        self.close_file();
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A publication failure whose staging file could not be removed afterwards.
#[derive(Debug)]
struct StagingCleanupFailed {
    primary: io::Error,
    staged: PathBuf,
    cleanup: io::Error,
}

impl fmt::Display for StagingCleanupFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}; staged file {} was not removed: {}",
            self.primary,
            self.staged.display(),
            self.cleanup
        )
    }
}

impl std::error::Error for StagingCleanupFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.primary)
    }
}

#[cfg(any(test, windows))]
fn partial_replacement_error(
    error: io::Error,
    staged: &Path,
    partial_state: PartialReplaceState,
) -> io::Error {
    let documented_state = match partial_state {
        PartialReplaceState::DestinationMayBeAbsent => "destination may be absent",
        PartialReplaceState::DestinationMovedAndMetadataInherited => {
            "original destination may have moved to another name; staged replacement may have inherited metadata"
        }
    };
    io::Error::new(
        error.kind(),
        format!(
            "{}; replacement may be partial; staged replacement preserved at {}; {documented_state}",
            error,
            staged.display()
        ),
    )
}

/// Comparison result for an artifact and an existing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactStatus {
    /// The existing file is byte-identical to the artifact.
    Current,
    /// The existing file differs from the artifact.
    Drifted,
}

/// Observed filesystem update during a file-delivery attempt.
///
/// Consult the caller's result or delivery receipt separately for synchronization failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactUpdate {
    /// The destination was created or atomically replaced.
    Replaced,
    /// Equal bytes were retained without replacing the destination.
    Unchanged,
}

/// An immutable UTF-8 artifact with shared hashing, checking, and publication behavior.
///
/// Direct artifact operations are single-file operations. They enforce regular-file and
/// symbolic-link safeguards and stage replacements atomically. They omit command-facing Windows
/// policy for namespaces, reserved-device names, drive-relative paths, and trailing-dot/space
/// components; generic checks such as a missing final name and embedded NUL code units still
/// apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextArtifact {
    contents: String,
}

impl TextArtifact {
    /// Compare the artifact to an existing regular file.
    ///
    /// Symbolic links and other non-regular paths are rejected. The opened handle is
    /// revalidated before reading; Unix additionally uses no-follow and nonblocking
    /// open flags so a concurrent path swap cannot redirect or block the check. This direct
    /// operation does not apply the command-facing Windows policy for namespaces, reserved-device
    /// names, drive-relative paths, or trailing-dot/space components; generic path checks still
    /// apply.
    ///
    /// # Errors
    ///
    /// The error reports invalid artifact metadata or a filesystem failure.
    pub fn check(&self, path: impl AsRef<Path>) -> io::Result<ArtifactStatus> {
        let path = path.as_ref();
        let mut file = open_regular_file(path, false)?;
        Ok(if file_matches(&mut file, self.bytes())? {
            ArtifactStatus::Current
        } else {
            ArtifactStatus::Drifted
        })
    }

    /// Atomically replace a file with this artifact on success.
    ///
    /// The file is staged and synchronized in the destination directory before
    /// replacement; symbolic links and other non-regular destinations are rejected.
    /// Metadata of an existing destination is carried over as follows: on Linux, its
    /// group owner and extended attributes (including the `system.posix_acl_access`
    /// ACL and security labels) where the caller is permitted to set them, then its
    /// mode bits; on other Unix platforms, only its mode bits; on Windows,
    /// `ReplaceFileW` keeps its ACL and attributes. New files are published with a
    /// private mode on Unix; callers can pre-create a file when another final mode is
    /// required. Windows' ACL-preserving replacement API has no supported write-through
    /// mode, so only the staged file can be explicitly synchronized there. If that API
    /// reports a documented partial move, the staged replacement is preserved and its
    /// recovery path is included in the returned error. Otherwise the staging file is
    /// removed on failure or unwind. On Unix, the parent directory, and the entry of
    /// each parent directory this call created, are synchronized after replacement; a
    /// synchronization failure is returned after the replacement has already occurred,
    /// while a filesystem that does not support directory synchronization is accepted.
    /// Use [`Self::write_detailed`] to distinguish those durability outcomes from
    /// pre-publication failures.
    ///
    /// This direct writer intentionally does not apply the command-facing Windows policy for
    /// namespaces, reserved DOS device names, drive-relative paths, or trailing-dot/space
    /// components. Generic checks such as a missing final name and embedded NUL code units still
    /// apply. Use the CLI or `Codegen::build` when that stricter policy is required.
    ///
    /// # Errors
    ///
    /// The error reports invalid artifact metadata or a filesystem failure.
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        write_atomically(path.as_ref(), self.bytes())
    }

    /// Publish this artifact and expose whether the parent directory was synchronized.
    ///
    /// Unlike [`Self::write`], this detailed result preserves the `PlatformUnsupported` and
    /// `DirectorySyncFailed` durability distinctions. Its direct writer has the same intentionally
    /// narrow Windows path boundary as [`Self::write`].
    #[doc(hidden)]
    pub fn write_detailed(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        write_atomically_detailed(path.as_ref(), self.bytes(), StagingScope::Direct)
    }

    /// Publish while the caller holds `path`'s artifact lock in lock namespace `namespace`.
    ///
    /// Staging files get a name derived from `namespace` and the output file name, and stale
    /// staging files with exactly that derivation are removed first; see [`StagingScope`].
    pub(crate) fn write_detailed_locked(
        &self,
        path: &Path,
        namespace: &[u8],
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        write_atomically_detailed(path, self.bytes(), StagingScope::Locked { namespace })
    }
}

#[cfg(test)]
mod artifact_check_tests {
    use super::{ArtifactStatus, RustArtifact, TEMP_FILE_COUNTER, TextArtifact};
    use std::{fs::File, sync::atomic::Ordering};

    fn output(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_artifact_check_{name}_{}_{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let output = directory.join("bindings.rs");
        (directory, output)
    }

    #[test]
    fn invalid_utf8_destination_is_drifted() {
        let (directory, output) = output("invalid_utf8");
        std::fs::write(&output, [0xff, 0xfe]).unwrap();

        assert_eq!(
            TextArtifact::new("bindings").check(&output).unwrap(),
            ArtifactStatus::Drifted
        );

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn oversized_destination_is_drifted_without_reading_contents() {
        let (directory, output) = output("oversized");
        File::create(&output).unwrap().set_len(1 << 30).unwrap();

        assert_eq!(
            TextArtifact::new("bindings").check(&output).unwrap(),
            ArtifactStatus::Drifted
        );

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn equal_text_and_rust_artifacts_are_current() {
        let (directory, output) = output("equal");
        let text = TextArtifact::new("bindings");
        let rust = RustArtifact::from_tokens(quote::quote! { pub fn bindings() {} }).unwrap();
        std::fs::write(&output, rust.bytes()).unwrap();

        assert_eq!(rust.check(&output).unwrap(), ArtifactStatus::Current);
        std::fs::write(&output, text.bytes()).unwrap();
        assert_eq!(text.check(&output).unwrap(), ArtifactStatus::Current);

        let _ = std::fs::remove_dir_all(directory);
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
pub(crate) fn open_regular_file(path: &Path, _for_sync: bool) -> io::Result<File> {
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
pub(crate) fn open_regular_file(path: &Path, for_sync: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    reject_non_regular_path(path, &std::fs::symlink_metadata(path)?)?;
    let file = OpenOptions::new()
        .read(true)
        // FlushFileBuffers requires write access, even when all bytes are retained.
        .write(for_sync)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    reject_non_regular_path(path, &file.metadata()?)?;
    Ok(file)
}

#[cfg(all(not(unix), not(windows)))]
pub(crate) fn open_regular_file(path: &Path, _for_sync: bool) -> io::Result<File> {
    reject_non_regular_path(path, &std::fs::symlink_metadata(path)?)?;
    let file = File::open(path)?;
    reject_non_regular_path(path, &file.metadata()?)?;
    Ok(file)
}

/// Compare bytes with bounded scratch memory, accepting non-UTF-8 drift as different bytes.
pub(crate) fn file_matches(file: &mut File, contents: &[u8]) -> io::Result<bool> {
    if file.metadata()?.len() != contents.len() as u64 {
        return Ok(false);
    }
    let mut buffer = [0_u8; 8192];
    for expected in contents.chunks(buffer.len()) {
        match file.read_exact(&mut buffer[..expected.len()]) {
            Ok(()) if &buffer[..expected.len()] == expected => {}
            Ok(()) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    match file.read_exact(&mut buffer[..1]) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(true),
        Ok(()) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Canonically formatted Rust source generated from a token stream.
///
/// Its direct `check` and `write` methods inherit [`TextArtifact`]'s single-file safeguards. On
/// Windows, they omit command-facing policy for namespaces, reserved-device names, drive-relative
/// paths, and trailing-dot/space components; generic checks such as a missing final name and
/// embedded NUL code units still apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustArtifact {
    text: TextArtifact,
}

impl RustArtifact {
    /// Compare the formatted source to an existing file.
    ///
    /// This direct operation does not apply command-facing Windows policy for namespaces,
    /// reserved-device names, drive-relative paths, or trailing-dot/space components; generic
    /// path checks still apply.
    ///
    /// # Errors
    ///
    /// The error reports invalid artifact metadata or a filesystem failure.
    pub fn check(&self, path: impl AsRef<Path>) -> io::Result<ArtifactStatus> {
        self.text.check(path)
    }

    /// Atomically replace a file with the formatted source.
    ///
    /// This direct writer has the same staging, metadata-preservation, and durability
    /// behavior as [`TextArtifact::write`]: per-file atomic replacement and special-file
    /// safeguards; on Linux, the replaced file's group owner and extended attributes,
    /// including its access ACL, where permitted; on other Unix platforms, only mode bits;
    /// on Windows, `ReplaceFileW` keeps the ACL. It does not apply command-facing Windows
    /// policy for namespaces, reserved-device names, drive-relative paths, or
    /// trailing-dot/space components. Generic checks such as a missing final name and
    /// embedded NUL code units still apply; use the CLI or `Codegen::build` for the
    /// stricter policy.
    ///
    /// # Errors
    ///
    /// The error reports invalid artifact metadata or a filesystem failure.
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        self.text.write(path)
    }

    /// Publish this artifact and expose whether the parent directory was synchronized.
    ///
    /// Unlike [`Self::write`], this detailed result preserves the `PlatformUnsupported` and
    /// `DirectorySyncFailed` durability distinctions. Its direct writer has the same intentionally
    /// narrow Windows path boundary as [`Self::write`].
    #[doc(hidden)]
    pub fn write_detailed(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        self.text.write_detailed(path)
    }
}

/// Who may own staging files with a given name, which decides whether stale ones can be swept.
#[derive(Debug, Clone, Copy)]
pub(crate) enum StagingScope<'a> {
    /// Direct writers hold no lock, so their staging names carry no owner and are never swept.
    Direct,
    /// The caller holds the destination's artifact lock in this lock namespace (host and
    /// lock root). Only such a holder creates staging files whose name embeds the hash of
    /// the namespace and output file name, and the lock excludes every other such writer, so
    /// any existing file with that exact name shape was left by a dead writer.
    Locked { namespace: &'a [u8] },
}

const STAGING_PREFIX: &str = ".pyo3-bindgen.";
const LOCKED_STAGING_PREFIX: &str = ".pyo3-bindgen.locked.";
const STAGING_SUFFIX: &str = ".tmp";

/// Hash binding locked staging names to one lock namespace and one output file name.
fn locked_staging_tag(namespace: &[u8], file_name: &std::ffi::OsStr) -> String {
    let mut input = namespace.to_vec();
    input.push(0);
    input.extend_from_slice(file_name.as_encoded_bytes());
    let hash = crate::stable_hash(input);
    hash.strip_prefix("fnv1a64:").unwrap_or(&hash).to_owned()
}

pub(crate) fn staging_file_name(
    scope: StagingScope<'_>,
    file_name: &std::ffi::OsStr,
    pid: u32,
    created_unix_nanos: u128,
    nonce: u64,
) -> String {
    let unique = format!("{pid:08x}.{created_unix_nanos:032x}.{nonce:016x}{STAGING_SUFFIX}");
    match scope {
        StagingScope::Direct => format!("{STAGING_PREFIX}{unique}"),
        StagingScope::Locked { namespace } => format!(
            "{LOCKED_STAGING_PREFIX}{}.{unique}",
            locked_staging_tag(namespace, file_name)
        ),
    }
}

/// Whether `name` is exactly a locked staging name for `tag`: the tagged prefix followed by
/// 8, 32, and 16 lowercase hex digits separated by dots, then `.tmp`.
fn is_locked_staging_name(name: &std::ffi::OsStr, tag: &str) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(unique) = name
        .strip_prefix(LOCKED_STAGING_PREFIX)
        .and_then(|rest| rest.strip_prefix(tag))
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(STAGING_SUFFIX))
    else {
        return false;
    };
    let fields: Vec<&str> = unique.split('.').collect();
    fields.len() == 3
        && fields.iter().zip([8, 32, 16]).all(|(field, width)| {
            field.len() == width
                && field
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// Remove staging files that a dead holder of this output's lock left behind.
///
/// Only regular files (not symlinks or directories) whose names match
/// [`is_locked_staging_name`] for this namespace and output are removed. The sweep never
/// fails publication: unreadable directories and removal errors are logged and skipped.
fn sweep_stale_locked_staging(parent: &Path, file_name: &std::ffi::OsStr, namespace: &[u8]) {
    let tag = locked_staging_tag(namespace, file_name);
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(
                parent = %parent.display(),
                error = %error,
                "could not scan for stale staging files"
            );
            return;
        }
    };
    for entry in entries.filter_map(Result::ok) {
        if !is_locked_staging_name(&entry.file_name(), &tag) {
            continue;
        }
        let stale = entry.path();
        match std::fs::symlink_metadata(&stale) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            _ => continue,
        }
        match std::fs::remove_file(&stale) {
            Ok(()) => tracing::info!(path = %stale.display(), "removed stale staging file"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %stale.display(),
                error = %error,
                "could not remove stale staging file"
            ),
        }
    }
}

fn write_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    match write_atomically_detailed(path, contents, StagingScope::Direct) {
        Ok(ArtifactWriteReceipt {
            durability: ArtifactDurability::DirectorySyncFailed(error),
        }) => Err(io::Error::new(
            error.kind(),
            format!(
                "artifact replacement already occurred, but parent directory synchronization failed after replacement: {error}"
            ),
        )),
        Ok(_) => Ok(()),
        Err(failure) => Err(failure.into_io_error()),
    }
}

fn write_atomically_detailed(
    path: &Path,
    contents: &[u8],
    scope: StagingScope<'_>,
) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
    let span = tracing::info_span!(
        "pyo3_bindgen.artifact.write",
        path = %path.display(),
        bytes = contents.len(),
    );
    let _entered = span.enter();
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("artifact path {} has no file name", path.display()),
        )
    })?;
    let destination_metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(ArtifactWriteFailure::NotPublished(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "artifact path {} must not be a symbolic link destination",
                    path.display()
                ),
            )));
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(ArtifactWriteFailure::NotPublished(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "artifact path {} exists but is not a regular file",
                    path.display()
                ),
            )));
        }
        Ok(metadata) => Some(metadata),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let destination_permissions = destination_metadata
        .as_ref()
        .map(std::fs::Metadata::permissions);

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let created_parents = create_parent_directories(parent)?;
    if let StagingScope::Locked { namespace } = scope {
        sweep_stale_locked_staging(parent, file_name, namespace);
    }

    let destination_exists = destination_permissions.is_some();
    let (temp_path, temp_file) = loop {
        let nonce = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let created_unix_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // Keep the staging component independent of the destination component's
        // length; a locked name embeds only a fixed-width hash of it. PID, timestamp, and
        // monotonic nonce make concurrent/process-reuse collisions improbable;
        // `create_new` remains the authoritative guard.
        let temp_path = parent.join(staging_file_name(
            scope,
            file_name,
            std::process::id(),
            created_unix_nanos,
            nonce,
        ));
        match create_staging_file(&temp_path, destination_exists.then_some(path)) {
            Ok(temp_file) => break (temp_path, temp_file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
    };
    let mut staging = StagingGuard::new(temp_path.clone(), temp_file);
    #[cfg(test)]
    maybe_inject_staging_unwind();

    let staged = (|| {
        let temp_file = staging.file()?;
        temp_file.write_all(contents)?;
        temp_file.sync_all()?;
        #[cfg(target_os = "linux")]
        if let Some(metadata) = destination_metadata.as_ref() {
            use std::os::unix::fs::MetadataExt;
            copy_linux_metadata(path, metadata.gid(), temp_file)?;
        }
        #[cfg(not(windows))]
        if let Some(permissions) = destination_permissions.as_ref() {
            // Apply the final mode only after all bytes are staged. This keeps
            // partial contents private and avoids writes clearing special bits.
            temp_file.set_permissions(permissions.clone())?;
            temp_file.sync_all()?;
        }
        Ok::<(), io::Error>(())
    })();
    if let Err(err) = staged {
        return Err(staging.discard(err).into());
    }

    #[cfg(test)]
    maybe_substitute_staged_path(&temp_path);
    let identity = staging
        .file()
        .and_then(|file| staged_path_matches_handle(&temp_path, file));
    match identity {
        Ok(true) => {}
        Ok(false) => {
            // The path no longer names our staged file; never remove what replaced it.
            staging.disarm();
            return Err(ArtifactWriteFailure::NotPublished(io::Error::other(
                format!(
                    "staged artifact path {} changed identity before replacement",
                    temp_path.display()
                ),
            )));
        }
        Err(error) => {
            staging.disarm();
            return Err(ArtifactWriteFailure::NotPublished(error));
        }
    }
    staging.close_file();

    let replaced = replace_file(&temp_path, path, destination_exists);
    // Replacement consumed the staged path, `into_failure` removes it, or a partial Windows
    // replacement preserves it for recovery; the guard no longer owns it in any case.
    staging.disarm();
    if let Err(failure) = replaced {
        return Err(failure.into_failure(&temp_path));
    }
    let durability = parent_directories_durability(parent, &created_parents);
    if let ArtifactDurability::DirectorySyncFailed(ref err) = durability {
        tracing::warn!(
            parent = %parent.display(),
            path = %path.display(),
            error = %err,
            "parent directory metadata sync failed after visible artifact replacement"
        );
    }
    tracing::info!("artifact published");
    Ok(ArtifactWriteReceipt { durability })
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
        Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL},
    };

    let mut security_descriptor = destination.map(windows_dacl).transpose()?.flatten();
    let mut security_attributes =
        security_descriptor
            .as_mut()
            .map(|descriptor| SECURITY_ATTRIBUTES {
                nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
                    .expect("Win32 structure sizes fit in u32"),
                lpSecurityDescriptor: descriptor.as_mut_ptr().cast(),
                bInheritHandle: 0,
            });
    let security_attributes = security_attributes
        .as_mut()
        .map_or(ptr::null(), |attributes| ptr::from_ref(attributes));
    let path = windows_path(path)?;
    let handle = unsafe {
        // SAFETY: `windows_path` rejects interior NULs and appends the required
        // terminator; the path and optional security descriptor stay alive for
        // this synchronous call. `security_attributes` is either null or points
        // to an initialized structure whose descriptor buffer remains owned by
        // `security_descriptor`. The returned value is checked against
        // `INVALID_HANDLE_VALUE` below.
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
        Ok(unsafe {
            // SAFETY: `handle` came from the successful `CreateFileW` call
            // above, so it is an owned file handle and not
            // `INVALID_HANDLE_VALUE`. `File` takes the sole responsibility for
            // closing it when dropped; no other owner retains this handle.
            File::from_raw_handle(handle.cast())
        })
    }
}

#[cfg(windows)]
fn windows_dacl(path: &Path) -> io::Result<Option<Vec<usize>>> {
    use std::{mem::size_of, ptr};
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED},
        Security::{DACL_SECURITY_INFORMATION, GetFileSecurityW},
    };

    let path = windows_path(path)?;
    let mut bytes_needed = 0;
    unsafe {
        // SAFETY: `path` is a live, NUL-terminated UTF-16 buffer. Passing a
        // null descriptor pointer with length zero is the documented size
        // probe, and `bytes_needed` is a valid writable DWORD for its output.
        // The probe's result is handled through `bytes_needed` and
        // `GetLastError` below.
        GetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            0,
            &raw mut bytes_needed,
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
        // SAFETY: `descriptor` has an allocation of at least `bytes_needed`
        // bytes and is properly aligned for the API's byte buffer; its pointer,
        // `path`, and the writable `bytes_needed` output remain valid for this
        // synchronous call. The BOOL result is checked before the descriptor
        // is returned, and `Vec` owns cleanup of the buffer.
        GetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
            bytes_needed,
            &raw mut bytes_needed,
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
        MOVEFILE_WRITE_THROUGH, MoveFileExW, ReplaceFileW,
    };

    let staged = windows_path(staged).map_err(ReplaceFailure::unchanged)?;
    let destination = windows_path(destination).map_err(ReplaceFailure::unchanged)?;
    let replaced = unsafe {
        // SAFETY: both path vectors are live, NUL-terminated UTF-16 buffers for
        // the duration of the synchronous call. The null arguments to
        // `ReplaceFileW` are its documented optional/reserved parameters; the
        // `MoveFileExW` destination is non-null. Both BOOL results are handled
        // below before interpreting `GetLastError`.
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

pub(crate) fn parent_directory_durability(parent: &Path) -> ArtifactDurability {
    parent_directories_durability(parent, &[])
}

fn parent_directories_durability(parent: &Path, created: &[PathBuf]) -> ArtifactDurability {
    #[cfg(unix)]
    {
        // `created` is top down and ends with the (absolute) parent itself. Synchronize the
        // directory holding the highest new entry first, then each new directory in turn.
        let targets = match created.first() {
            None => vec![parent.to_path_buf()],
            Some(first) => first
                .parent()
                .map(Path::to_path_buf)
                .into_iter()
                .chain(created.iter().cloned())
                .collect(),
        };
        for target in targets {
            match sync_parent_directory(&target) {
                Ok(()) => {}
                Err(error) if unsupported_directory_sync(&error) => {
                    return ArtifactDurability::PlatformUnsupported;
                }
                Err(error) => return ArtifactDurability::DirectorySyncFailed(error),
            }
        }
        ArtifactDurability::DirectorySynchronized
    }

    #[cfg(not(unix))]
    {
        let _ = (parent, created);
        ArtifactDurability::PlatformUnsupported
    }
}

/// Create missing parent directories and return the directories this call created, top down.
///
/// A directory that was missing but appeared concurrently is included too, because its
/// creator may not have synchronized its entry yet.
fn create_parent_directories(parent: &Path) -> io::Result<Vec<PathBuf>> {
    if std::fs::metadata(parent).is_ok_and(|metadata| metadata.is_dir()) {
        return Ok(Vec::new());
    }
    let absolute = if parent.is_absolute() {
        parent.to_path_buf()
    } else {
        std::env::current_dir()?.join(parent)
    };
    let mut created = Vec::new();
    create_missing_directory(&absolute, &mut created)?;
    Ok(created)
}

fn create_missing_directory(directory: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
    match std::fs::create_dir(directory) {
        Ok(()) => {
            created.push(directory.to_path_buf());
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return if std::fs::metadata(directory)?.is_dir() {
                created.push(directory.to_path_buf());
                Ok(())
            } else {
                Err(error)
            };
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let Some(ancestor) = directory
        .parent()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
    else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("cannot create directory {}", directory.display()),
        ));
    };
    if !std::fs::metadata(ancestor).is_ok_and(|metadata| metadata.is_dir()) {
        create_missing_directory(ancestor, created)?;
    }
    match std::fs::create_dir(directory) {
        Ok(()) => created.push(directory.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !std::fs::metadata(directory)?.is_dir() {
                return Err(error);
            }
            created.push(directory.to_path_buf());
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

#[cfg(unix)]
fn staged_path_matches_handle(path: &Path, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let open = file.metadata()?;
    let staged = std::fs::symlink_metadata(path)?;
    Ok(staged.file_type().is_file() && open.dev() == staged.dev() && open.ino() == staged.ino())
}

#[cfg(windows)]
fn staged_path_matches_handle(path: &Path, file: &File) -> io::Result<bool> {
    // `FileIdInfo` needs no access right, so the write-only, unshared staging handle and
    // an attribute-only path reference can both be queried while the handle is open.
    let open = crate::publication::opened_file_identity(file, path).map_err(io::Error::other)?;
    let staged = std::fs::symlink_metadata(path)?;
    let current = crate::publication::existing_file_identity(path).map_err(io::Error::other)?;
    Ok(staged.file_type().is_file() && current.as_ref() == Some(&open))
}

#[cfg(all(not(unix), not(windows)))]
fn staged_path_matches_handle(path: &Path, file: &File) -> io::Result<bool> {
    let open = file.metadata()?;
    let staged = std::fs::symlink_metadata(path)?;
    Ok(staged.file_type().is_file()
        && open.len() == staged.len()
        && open.modified().ok() == staged.modified().ok())
}

/// Copy the replaced file's group owner and extended attributes onto the staged handle.
///
/// This covers `system.posix_acl_access` and security labels. `EPERM` from `fchown` and
/// `ENOTSUP`/`EPERM` from attribute operations are ignored, so an unprivileged writer keeps
/// what it may; any other error aborts the replacement before it becomes visible. Attributes
/// are read from the destination path without following a final symlink.
#[cfg(target_os = "linux")]
fn copy_linux_metadata(destination: &Path, gid: u32, staged: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let changed = unsafe {
        // SAFETY: `staged` is an open descriptor for the call's duration; uid `-1` leaves the
        // owner unchanged.
        libc::fchown(staged.as_raw_fd(), libc::uid_t::MAX, gid)
    };
    if changed != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EPERM) {
            return Err(error);
        }
    }

    let path = std::ffi::CString::new(destination.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "artifact path contains a NUL byte",
        )
    })?;
    let names = match read_xattr_buffer(|buffer, size| unsafe {
        // SAFETY: `path` is NUL-terminated; `buffer` is null with size zero or writable for
        // `size` bytes.
        libc::llistxattr(path.as_ptr(), buffer.cast(), size)
    }) {
        Ok(names) => names,
        Err(error) if ignored_xattr_error(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    for name in names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = std::ffi::CString::new(name).map_err(io::Error::other)?;
        let value = match read_xattr_buffer(|buffer, size| unsafe {
            // SAFETY: both strings are NUL-terminated; `buffer` is null with size zero or
            // writable for `size` bytes.
            libc::lgetxattr(path.as_ptr(), name.as_ptr(), buffer.cast(), size)
        }) {
            Ok(value) => value,
            // The attribute disappeared after listing; there is nothing left to copy.
            Err(error) if error.raw_os_error() == Some(libc::ENODATA) => continue,
            Err(error) if ignored_xattr_error(&error) => continue,
            Err(error) => return Err(error),
        };
        let copied = unsafe {
            // SAFETY: `staged` is open, `name` is NUL-terminated, and `value` is readable for
            // its length.
            libc::fsetxattr(
                staged.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if copied != 0 {
            let error = io::Error::last_os_error();
            if !ignored_xattr_error(&error) {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Run a size-query-then-read xattr call, retrying when the value grows in between.
#[cfg(target_os = "linux")]
fn read_xattr_buffer(mut call: impl FnMut(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
    loop {
        let size = call(std::ptr::null_mut(), 0);
        let Ok(size) = usize::try_from(size) else {
            return Err(io::Error::last_os_error());
        };
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buffer = vec![0_u8; size];
        let loaded = call(buffer.as_mut_ptr(), buffer.len());
        if let Ok(loaded) = usize::try_from(loaded) {
            buffer.truncate(loaded);
            return Ok(buffer);
        }
        let error = io::Error::last_os_error();
        // `ERANGE`: the list or value grew after the size query; query again.
        if error.raw_os_error() != Some(libc::ERANGE) {
            return Err(error);
        }
    }
}

#[cfg(target_os = "linux")]
fn ignored_xattr_error(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        code == libc::ENOTSUP || code == libc::EOPNOTSUPP || code == libc::EPERM
    })
}

/// Directory `fsync` errors meaning "this filesystem cannot synchronize directories".
#[cfg(unix)]
fn unsupported_directory_sync(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
        || error.raw_os_error().is_some_and(|code| {
            code == libc::EINVAL || code == libc::ENOTSUP || code == libc::EOPNOTSUPP
        })
}

// Only the Unix parent-directory sync path can have its failure injected, and the tests that
// do so are themselves Unix-only.
#[cfg(all(test, unix))]
fn inject_parent_directory_sync_failure() {
    INJECT_PARENT_DIRECTORY_SYNC_FAILURE.with(|failure| failure.set(true));
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    #[cfg(test)]
    DIRECTORY_SYNC_TRACE.with(|trace| trace.borrow_mut().push(parent.to_path_buf()));
    #[cfg(test)]
    if INJECT_PARENT_DIRECTORY_SYNC_FAILURE.with(|failure| {
        let injected = failure.get();
        failure.set(false);
        injected
    }) {
        return Err(io::Error::other("injected parent directory sync failure"));
    }
    #[cfg(test)]
    if INJECT_UNSUPPORTED_DIRECTORY_SYNC.with(|failure| {
        let injected = failure.get();
        failure.set(false);
        injected
    }) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }

    File::open(parent)?.sync_all()
}

#[cfg(test)]
fn maybe_substitute_staged_path(path: &Path) {
    if INJECT_STAGED_PATH_SUBSTITUTION.with(|flag| {
        let enabled = flag.get();
        flag.set(false);
        enabled
    }) {
        let moved = path.with_extension("moved");
        std::fs::rename(path, moved).unwrap();
        std::fs::write(path, b"substituted staging path").unwrap();
    }
}

/// Makes the next staged write on this thread abort the process right after its staging
/// file is created, as a killed writer would leave it.
#[cfg(test)]
pub(crate) fn inject_staging_abort() {
    INJECT_STAGING_ABORT.with(|flag| flag.set(true));
}

#[cfg(test)]
fn maybe_inject_staging_unwind() {
    if INJECT_STAGING_ABORT.with(std::cell::Cell::get) {
        std::process::abort();
    }
    if INJECT_STAGING_UNWIND.with(|flag| {
        let enabled = flag.get();
        flag.set(false);
        enabled
    }) {
        panic!("injected staging unwind");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::windows_path;
    use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf};

    #[test]
    fn windows_path_rejects_an_interior_nul() {
        let wide = "be\0yond".encode_utf16().collect::<Vec<_>>();
        let path = PathBuf::from(OsString::from_wide(&wide));

        let error = windows_path(&path).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[cfg(test)]
mod replace_failure_tests {
    use super::{ArtifactWriteFailure, ReplaceFailure};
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
        assert!(
            error
                .to_string()
                .contains("original destination may have moved")
        );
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

    #[test]
    fn staging_cleanup_failures_extend_the_primary_error_and_keep_its_kind() {
        let staged = staged_file("cleanup");
        let directory = staged.parent().unwrap().to_path_buf();
        // A directory cannot be removed as a file on any supported platform.
        let error = ReplaceFailure::unchanged(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "replace denied",
        ))
        .finish(&directory);
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let message = error.to_string();
        assert!(
            message.starts_with("replace denied; staged file "),
            "{message}"
        );
        assert!(
            message.contains(&directory.display().to_string()),
            "{message}"
        );
        assert!(message.contains(" was not removed: "), "{message}");
        let inner = error
            .get_ref()
            .expect("cleanup context wraps the primary error");
        assert_eq!(inner.source().unwrap().to_string(), "replace denied");
        assert!(directory.is_dir());

        // Removed and already-absent staging files leave the primary error untouched.
        for _ in 0..2 {
            let error =
                ReplaceFailure::unchanged(io::Error::from_raw_os_error(1175)).finish(&staged);
            assert_eq!(error.raw_os_error(), Some(1175));
            assert!(!staged.exists());
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn known_windows_partial_replace_is_typed_as_possibly_published() {
        let staged = staged_file("typed_partial_1176");

        let failure = ReplaceFailure::from_windows_error(io::Error::from_raw_os_error(1176))
            .into_failure(&staged);

        match failure {
            ArtifactWriteFailure::PossiblyPublished { error, staged_path } => {
                assert!(error.to_string().contains("destination may be absent"));
                assert_eq!(staged_path, staged);
            }
            ArtifactWriteFailure::NotPublished(_) => {
                panic!("known partial replacement must be possibly published")
            }
        }
        assert_eq!(std::fs::read(&staged).unwrap(), b"replacement bytes");
        let _ = std::fs::remove_dir_all(staged.parent().unwrap());
    }
}

#[cfg(unix)]
#[cfg(test)]
mod detailed_write_tests {
    use super::{ArtifactDurability, TextArtifact};
    use std::io;

    fn output(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_artifact_detailed_{name}_{}_{}",
            std::process::id(),
            super::TEMP_FILE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let output = directory.join("bindings.rs");
        (directory, output)
    }

    #[test]
    fn injected_parent_sync_failure_is_reported_after_detailed_publication() {
        let (directory, output) = output("detailed_failure");
        let artifact = TextArtifact::new("detailed replacement");
        super::inject_parent_directory_sync_failure();

        let receipt = artifact.write_detailed(&output).unwrap();

        match receipt.durability {
            ArtifactDurability::DirectorySyncFailed(error) => {
                assert_eq!(error.kind(), io::ErrorKind::Other);
                assert!(error.to_string().contains("injected"));
            }
            durability => panic!("expected durability failure, got {durability:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&output).unwrap(),
            artifact.contents()
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn injected_parent_sync_failure_makes_wrapper_return_an_error_after_publication() {
        let (directory, output) = output("wrapper_failure");
        let artifact = TextArtifact::new("wrapper replacement");
        super::inject_parent_directory_sync_failure();

        let error = artifact.write(&output).unwrap_err();

        assert!(error.to_string().contains("replacement already occurred"));
        assert_eq!(
            std::fs::read_to_string(&output).unwrap(),
            artifact.contents()
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn unsupported_directory_sync_is_reported_as_platform_unsupported() {
        let (directory, output) = output("unsupported_sync");
        super::INJECT_UNSUPPORTED_DIRECTORY_SYNC.with(|failure| failure.set(true));

        let receipt = TextArtifact::new("published despite unsupported sync")
            .write_detailed(&output)
            .unwrap();

        assert!(matches!(
            receipt.durability,
            ArtifactDurability::PlatformUnsupported
        ));
        assert_eq!(
            std::fs::read_to_string(&output).unwrap(),
            "published despite unsupported sync"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn created_parent_entries_are_synchronized_from_top_down() {
        let root = std::env::temp_dir().join(format!(
            "pyo3_bindgen_artifact_nested_{}_{}",
            std::process::id(),
            super::TEMP_FILE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let output = root.join("level_one/level_two/bindings.rs");
        super::DIRECTORY_SYNC_TRACE.with(|trace| trace.borrow_mut().clear());

        let receipt = TextArtifact::new("nested output")
            .write_detailed(&output)
            .unwrap();

        assert!(matches!(
            receipt.durability,
            ArtifactDurability::DirectorySynchronized
        ));
        let trace = super::DIRECTORY_SYNC_TRACE.with(|trace| trace.borrow().clone());
        assert_eq!(
            trace,
            vec![
                root.parent().unwrap().to_path_buf(),
                root.clone(),
                root.join("level_one"),
                root.join("level_one/level_two"),
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn staged_path_identity_change_is_rejected_without_deleting_substitution() {
        let (directory, output) = output("stage_identity");
        std::fs::write(&output, b"original destination").unwrap();
        super::INJECT_STAGED_PATH_SUBSTITUTION.with(|flag| flag.set(true));

        let error = TextArtifact::new("new destination")
            .write_detailed(&output)
            .unwrap_err();

        match error {
            super::ArtifactWriteFailure::NotPublished(error) => {
                assert!(error.to_string().contains("changed identity"));
            }
            super::ArtifactWriteFailure::PossiblyPublished { .. } => {
                panic!("identity mismatch must be classified as not published")
            }
        }
        assert_eq!(std::fs::read(&output).unwrap(), b"original destination");
        let substituted = std::fs::read_dir(&directory)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|extension| extension == "tmp"))
            .expect("substituted staging path must not be removed");
        assert_eq!(
            std::fs::read(substituted).unwrap(),
            b"substituted staging path"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn staging_file_is_removed_during_unwind() {
        let (directory, output) = output("stage_unwind");
        super::INJECT_STAGING_UNWIND.with(|flag| flag.set(true));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = TextArtifact::new("unwind").write_detailed(&output);
        }));

        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(target_os = "linux")]
    fn set_test_xattr(path: &std::ffi::CStr, name: &str, value: &[u8]) -> io::Result<()> {
        let name = std::ffi::CString::new(name).unwrap();
        let set = unsafe {
            // SAFETY: both strings are NUL-terminated and `value` is readable for its length.
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if set == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(target_os = "linux")]
    fn get_test_xattr(path: &std::ffi::CStr, name: &str) -> Option<Vec<u8>> {
        let name = std::ffi::CString::new(name).unwrap();
        super::read_xattr_buffer(|buffer, size| unsafe {
            // SAFETY: both strings are NUL-terminated and `buffer` is null or writable for
            // `size` bytes.
            libc::getxattr(path.as_ptr(), name.as_ptr(), buffer.cast(), size)
        })
        .ok()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_replacement_copies_group_acl_and_extended_attributes() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        const ACL: &str = "system.posix_acl_access";
        const USER_XATTR: &str = "user.pyo3_bindgen_test";
        let (directory, output) = output("linux_metadata");
        std::fs::write(&output, b"old").unwrap();
        let path = std::ffi::CString::new(output.as_os_str().as_bytes()).unwrap();

        // Move the destination to a supplementary group, if the user has one.
        let mut groups: Vec<libc::gid_t> = vec![0; 256];
        let count = unsafe {
            // SAFETY: `groups` is writable for the passed number of entries.
            libc::getgroups(
                libc::c_int::try_from(groups.len()).unwrap(),
                groups.as_mut_ptr(),
            )
        };
        groups.truncate(usize::try_from(count).unwrap());
        let primary = std::fs::metadata(&output).unwrap().gid();
        let expected_group =
            groups
                .into_iter()
                .find(|group| *group != primary)
                .map_or(primary, |group| {
                    std::os::unix::fs::chown(&output, None, Some(group)).unwrap();
                    group
                });

        // An access ACL granting the owner read-only access through a named-user entry.
        let uid = std::fs::metadata(&output).unwrap().uid();
        let mut acl = 2_u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [
            (0x01_u16, 6_u16, u32::MAX),
            (0x02, 4, uid),
            (0x04, 4, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX),
        ] {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&perm.to_le_bytes());
            acl.extend_from_slice(&id.to_le_bytes());
        }
        let supported = |result: io::Result<()>| match result {
            Ok(()) => true,
            Err(error)
                if error
                    .raw_os_error()
                    .is_some_and(|code| code == libc::ENOTSUP || code == libc::EPERM) =>
            {
                false
            }
            Err(error) => panic!("could not set a test extended attribute: {error}"),
        };
        let user_xattr = supported(set_test_xattr(&path, USER_XATTR, b"metadata"));
        let acl_set = supported(set_test_xattr(&path, ACL, &acl));
        let old_acl = get_test_xattr(&path, ACL);
        let old_mode = std::fs::metadata(&output).unwrap().permissions().mode() & 0o7777;

        TextArtifact::new("new").write_detailed(&output).unwrap();

        let metadata = std::fs::metadata(&output).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), b"new");
        assert_eq!(metadata.gid(), expected_group, "group owner was not copied");
        assert_eq!(metadata.permissions().mode() & 0o7777, old_mode);
        if user_xattr {
            assert_eq!(
                get_test_xattr(&path, USER_XATTR).as_deref(),
                Some(&b"metadata"[..]),
                "user extended attribute was not copied"
            );
        }
        if acl_set {
            assert!(old_acl.is_some());
            assert_eq!(
                get_test_xattr(&path, ACL),
                old_acl,
                "access ACL was not copied"
            );
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    fn locked_name(namespace: &[u8], file_name: &str, nonce: u64) -> String {
        super::staging_file_name(
            super::StagingScope::Locked { namespace },
            std::ffi::OsStr::new(file_name),
            0x1234,
            0xabc,
            nonce,
        )
    }

    #[test]
    fn locked_publication_sweeps_stale_staging_files_for_its_output() {
        let (directory, output) = output("stale_sweep");
        let namespace = b"host\0/locks";
        // A killed lock holder left these behind: one plain, one read-only.
        let stale = directory.join(locked_name(namespace, "bindings.rs", 1));
        let read_only = directory.join(locked_name(namespace, "bindings.rs", 2));
        std::fs::write(&stale, b"partial").unwrap();
        std::fs::write(&read_only, b"partial").unwrap();
        let mut permissions = std::fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&read_only, permissions).unwrap();

        TextArtifact::new("published")
            .write_detailed_locked(&output, namespace)
            .unwrap();

        assert_eq!(std::fs::read(&output).unwrap(), b"published");
        assert!(!stale.exists(), "stale staging file survived");
        assert!(!read_only.exists(), "read-only stale staging file survived");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn locked_publication_sweep_spares_other_outputs_and_non_matching_files() {
        let (directory, output) = output("stale_sweep_negative");
        let namespace = b"host\0/locks";
        let tag = super::locked_staging_tag(namespace, std::ffi::OsStr::new("bindings.rs"));
        let kept = [
            // Another output's, another lock namespace's, and a direct writer's staging files.
            locked_name(namespace, "other.rs", 1),
            locked_name(b"other-host\0/locks", "bindings.rs", 1),
            format!(".pyo3-bindgen.{:08x}.{:032x}.{:016x}.tmp", 1, 2, 3),
            // Near misses of this output's pattern and an ordinary user file.
            format!(".pyo3-bindgen.locked.{tag}.junk.tmp"),
            format!(
                ".pyo3-bindgen.locked.{tag}.00001234.{:032x}.{:016x}.tmp.bak",
                2, 3
            ),
            format!(
                ".pyo3-bindgen.locked.{tag}.0000123G.{:032x}.{:016x}.tmp",
                2, 3
            ),
            "notes.tmp".to_owned(),
        ];
        for name in &kept {
            std::fs::write(directory.join(name), b"keep").unwrap();
        }
        // A matching directory and a matching symlink are never removed.
        let matching_directory = directory.join(locked_name(namespace, "bindings.rs", 7));
        std::fs::create_dir(&matching_directory).unwrap();
        #[cfg(unix)]
        let matching_link = {
            let link = directory.join(locked_name(namespace, "bindings.rs", 8));
            std::os::unix::fs::symlink(directory.join("notes.tmp"), &link).unwrap();
            link
        };

        TextArtifact::new("published")
            .write_detailed_locked(&output, namespace)
            .unwrap();

        for name in &kept {
            assert_eq!(
                std::fs::read(directory.join(name)).unwrap(),
                b"keep",
                "{name} was removed"
            );
        }
        assert!(matching_directory.is_dir());
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(&matching_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // The direct writer never sweeps, even for its own output's locked names.
        let stale = directory.join(locked_name(namespace, "bindings.rs", 9));
        std::fs::write(&stale, b"partial").unwrap();
        TextArtifact::new("direct").write_detailed(&output).unwrap();
        assert!(stale.exists());
        let _ = std::fs::remove_dir_all(directory);
    }
}
