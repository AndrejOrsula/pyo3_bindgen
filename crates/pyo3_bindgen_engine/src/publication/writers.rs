//! Locked artifact writers and the internal publication fault-injection hooks.

#[cfg(feature = "__internal-test-hooks")]
use crate::artifact::ArtifactDurability;
use crate::artifact::{ArtifactWriteFailure, TextArtifact};
use std::fs::File;
use std::path::Path;

/// Publish a session target whose artifact lock the caller holds.
///
/// The staging name is bound to this host and lock root so a stale staging file left by a
/// killed holder of the same lock can be swept. Without a lock namespace (unsupported
/// platform) the direct writer is used and nothing is swept.
fn write_locked_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    match locked_staging_namespace() {
        Some(namespace) => artifact.write_detailed_locked(path, &namespace),
        None => artifact.write_detailed(path),
    }
}

/// The scope within which artifact locks exclude each other: this host and lock root.
pub(super) fn locked_staging_namespace() -> Option<Vec<u8>> {
    let directory = super::locking::artifact_lock_directory().ok()?;
    let mut namespace = host_name()?;
    namespace.push(0);
    namespace.extend_from_slice(directory.as_os_str().as_encoded_bytes());
    Some(namespace)
}

#[cfg(unix)]
fn host_name() -> Option<Vec<u8>> {
    let mut buffer = [0_u8; 256];
    let status = unsafe {
        // SAFETY: `buffer` is writable for its full length, which is passed as the bound.
        libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len())
    };
    if status != 0 {
        return None;
    }
    let length = buffer.iter().position(|byte| *byte == 0)?;
    Some(buffer[..length].to_vec())
}

#[cfg(not(unix))]
fn host_name() -> Option<Vec<u8>> {
    std::env::var_os("COMPUTERNAME").map(|name| name.as_encoded_bytes().to_vec())
}

/// Write the generated artifact, honouring an injected failure when the test hooks are compiled in.
///
/// A default build has no injection state at all: this reduces to the real write, and the selector
/// type below does not exist. Exporting a way to fail a real publication is exactly what the
/// `__internal-test-hooks` feature keeps out of published crates.
#[cfg(not(feature = "__internal-test-hooks"))]
pub(super) fn write_output_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

pub(super) fn synchronize_unchanged_output_artifact(
    file: &File,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    let synchronize = || {
        // Unix flushes through the read-only comparison handle. Windows `FlushFileBuffers`
        // needs write access, which a read-only up-to-date output cannot grant, so the
        // unchanged bytes are not flushed there.
        #[cfg(not(windows))]
        file.sync_all()?;
        #[cfg(windows)]
        let _ = file;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        Ok(crate::artifact::ArtifactWriteReceipt {
            durability: crate::artifact::parent_directory_durability(parent),
        })
    };
    #[cfg(feature = "__internal-test-hooks")]
    {
        test_hooks::output_operation(synchronize)
    }
    #[cfg(not(feature = "__internal-test-hooks"))]
    {
        synchronize()
    }
}

#[cfg(not(feature = "__internal-test-hooks"))]
pub(super) fn write_report_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

#[cfg(not(feature = "__internal-test-hooks"))]
pub(super) fn write_analysis_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

#[cfg(not(feature = "__internal-test-hooks"))]
pub(super) fn write_semantic_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

#[cfg(feature = "__internal-test-hooks")]
mod test_hooks {
    use super::{
        ArtifactDurability, ArtifactWriteFailure, Path, TextArtifact, write_locked_artifact,
    };
    use crate::artifact::ArtifactWriteReceipt;
    use std::io;

    /// Fault-injection selector used by the publication guarantee tests.
    #[doc(hidden)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TestPublicationFailure {
        NotPublished,
        DirectorySyncFailed,
        PlatformUnsupported,
    }

    thread_local! {
        static INJECT_OUTPUT_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
        static INJECT_REPORT_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
        static INJECT_ANALYSIS_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
        static INJECT_SEMANTIC_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
    }

    #[doc(hidden)]
    pub fn inject_output_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_OUTPUT_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    #[doc(hidden)]
    pub fn inject_report_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_REPORT_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    #[doc(hidden)]
    pub fn inject_analysis_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_ANALYSIS_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    #[doc(hidden)]
    pub fn inject_semantic_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_SEMANTIC_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    fn injected(
        failure: TestPublicationFailure,
        write: impl FnOnce() -> Result<ArtifactWriteReceipt, ArtifactWriteFailure>,
        what: &'static str,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        match failure {
            TestPublicationFailure::NotPublished => Err(ArtifactWriteFailure::NotPublished(
                io::Error::other(format!("injected {what} write failure")),
            )),
            TestPublicationFailure::DirectorySyncFailed => write().map(|_| ArtifactWriteReceipt {
                durability: ArtifactDurability::DirectorySyncFailed(io::Error::other(format!(
                    "injected {what} directory sync failure"
                ))),
            }),
            TestPublicationFailure::PlatformUnsupported => write().map(|_| ArtifactWriteReceipt {
                durability: ArtifactDurability::PlatformUnsupported,
            }),
        }
    }

    pub(in crate::publication) fn write_output_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        output_operation(|| write_locked_artifact(artifact, path))
    }

    pub(super) fn output_operation(
        operation: impl FnOnce() -> Result<ArtifactWriteReceipt, ArtifactWriteFailure>,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        match INJECT_OUTPUT_FAILURE.with(std::cell::Cell::take) {
            Some(failure) => injected(failure, operation, "output"),
            None => operation(),
        }
    }

    pub(in crate::publication) fn write_report_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        INJECT_REPORT_FAILURE
            .with(std::cell::Cell::take)
            .map_or_else(
                || write_locked_artifact(artifact, path),
                |failure| injected(failure, || write_locked_artifact(artifact, path), "report"),
            )
    }

    pub(in crate::publication) fn write_analysis_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        INJECT_ANALYSIS_FAILURE
            .with(std::cell::Cell::take)
            .map_or_else(
                || write_locked_artifact(artifact, path),
                |failure| {
                    injected(
                        failure,
                        || write_locked_artifact(artifact, path),
                        "analysis",
                    )
                },
            )
    }

    pub(in crate::publication) fn write_semantic_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        INJECT_SEMANTIC_FAILURE
            .with(std::cell::Cell::take)
            .map_or_else(
                || write_locked_artifact(artifact, path),
                |failure| {
                    injected(
                        failure,
                        || write_locked_artifact(artifact, path),
                        "semantic manifest",
                    )
                },
            )
    }
}

#[cfg(feature = "__internal-test-hooks")]
pub use test_hooks::{
    TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};

#[cfg(feature = "__internal-test-hooks")]
pub(super) use test_hooks::{write_analysis_artifact, write_semantic_artifact};

#[cfg(feature = "__internal-test-hooks")]
pub(super) use test_hooks::{write_output_artifact, write_report_artifact};
