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

use std::path::PathBuf;
use std::{fmt, io};

mod value;
mod write;
use std::error;
#[cfg(test)]
pub(crate) use write::inject_staging_abort;
#[cfg(test)]
pub(crate) use write::staging_file_name;
pub(crate) use write::{file_matches, open_regular_file, parent_directory_durability};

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

impl error::Error for ArtifactWriteFailure {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::NotPublished(error) | Self::PossiblyPublished { error, .. } => Some(error),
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
