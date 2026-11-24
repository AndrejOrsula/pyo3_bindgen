//! Locked artifact writers and the internal publication fault-injection hooks.

#[cfg(feature = "__internal-test-hooks")]
use crate::artifact::ArtifactDurability;
use crate::artifact::{self, ArtifactWriteFailure, ArtifactWriteReceipt, TextArtifact};
#[cfg(not(unix))]
use std::env;
use std::fs::File;
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub(super) enum ArtifactTarget {
    Output,
    Report,
    Analysis,
    SemanticManifest,
}

impl ArtifactTarget {
    /// Write under the caller's artifact lock. Its host-specific namespace lets the writer
    /// sweep staging files left by a previous lock holder. Platforms without that namespace
    /// use the ordinary writer.
    pub(super) fn write(
        self,
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        run_write(self, || match locked_staging_namespace() {
            Some(namespace) => artifact.write_detailed_locked(path, &namespace),
            None => artifact.write_detailed(path),
        })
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
    // SAFETY: `buffer` is writable for its full length, which is passed as the bound.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let length = buffer.iter().position(|byte| *byte == 0)?;
    Some(buffer[..length].to_vec())
}

#[cfg(not(unix))]
fn host_name() -> Option<Vec<u8>> {
    env::var_os("COMPUTERNAME").map(|name| name.as_encoded_bytes().to_vec())
}

#[cfg(not(feature = "__internal-test-hooks"))]
fn run_write(
    _target: ArtifactTarget,
    write: impl FnOnce() -> Result<ArtifactWriteReceipt, ArtifactWriteFailure>,
) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
    write()
}

#[cfg(feature = "__internal-test-hooks")]
use test_hooks::run_write;

pub(super) fn synchronize_unchanged_output_artifact(
    file: &File,
    path: &Path,
) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
    run_write(ArtifactTarget::Output, || {
        // Unix flushes through the read-only comparison handle. Windows `FlushFileBuffers`
        // needs write access, which a read-only up-to-date output cannot grant, so the
        // unchanged bytes are not flushed there.
        #[cfg(not(windows))]
        file.sync_all()?;
        #[cfg(windows)]
        let _ = file;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        Ok(ArtifactWriteReceipt {
            durability: artifact::parent_directory_durability(parent),
        })
    })
}

#[cfg(feature = "__internal-test-hooks")]
mod test_hooks {
    use super::{ArtifactDurability, ArtifactTarget, ArtifactWriteFailure};
    use crate::artifact::ArtifactWriteReceipt;
    use std::cell::Cell;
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
        static INJECT_OUTPUT_FAILURE: Cell<Option<TestPublicationFailure>> =
            const { Cell::new(None) };
        static INJECT_REPORT_FAILURE: Cell<Option<TestPublicationFailure>> =
            const { Cell::new(None) };
        static INJECT_ANALYSIS_FAILURE: Cell<Option<TestPublicationFailure>> =
            const { Cell::new(None) };
        static INJECT_SEMANTIC_FAILURE: Cell<Option<TestPublicationFailure>> =
            const { Cell::new(None) };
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

    pub(super) fn run_write(
        target: ArtifactTarget,
        write: impl FnOnce() -> Result<ArtifactWriteReceipt, ArtifactWriteFailure>,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        let (slot, what) = match target {
            ArtifactTarget::Output => (&INJECT_OUTPUT_FAILURE, "output"),
            ArtifactTarget::Report => (&INJECT_REPORT_FAILURE, "report"),
            ArtifactTarget::Analysis => (&INJECT_ANALYSIS_FAILURE, "analysis"),
            ArtifactTarget::SemanticManifest => (&INJECT_SEMANTIC_FAILURE, "semantic manifest"),
        };
        match slot.with(Cell::take) {
            None => write(),
            Some(TestPublicationFailure::NotPublished) => Err(ArtifactWriteFailure::NotPublished(
                io::Error::other(format!("injected {what} write failure")),
            )),
            Some(TestPublicationFailure::DirectorySyncFailed) => {
                write().map(|_| ArtifactWriteReceipt {
                    durability: ArtifactDurability::DirectorySyncFailed(io::Error::other(format!(
                        "injected {what} directory sync failure"
                    ))),
                })
            }
            Some(TestPublicationFailure::PlatformUnsupported) => {
                write().map(|_| ArtifactWriteReceipt {
                    durability: ArtifactDurability::PlatformUnsupported,
                })
            }
        }
    }
}

#[cfg(feature = "__internal-test-hooks")]
pub use test_hooks::{
    TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};
