//! IR input opening and output/report delivery into typed publication attempts.

use super::identity::{self, ArtifactPath, ArtifactPaths};
use super::outcome::{
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, OperationCode,
    OperationFailure,
};
use super::session::{
    PublicationAttempt, PublicationPolicy, PublicationSession, ReportWriteAttempt,
};
use super::writers::write_report_artifact;
use crate::artifact::{ArtifactDurability, ArtifactUpdate, ArtifactWriteFailure, TextArtifact};
use crate::report::GenerationReport;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;

/// Input-file open failure that distinguishes transport errors from identity races.
#[doc(hidden)]
#[derive(Debug)]
pub enum IrArtifactOpenError {
    NoPath,
    Read(io::Error),
    Revalidation(String),
}

impl fmt::Display for IrArtifactOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPath => formatter.write_str("publication request has no IR path"),
            Self::Read(error) => error.fmt(formatter),
            Self::Revalidation(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for IrArtifactOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoPath | Self::Revalidation(_) => None,
            Self::Read(error) => Some(error),
        }
    }
}

/// Open the IR path and prove that the opened regular file is the snapshotted file.
#[doc(hidden)]
pub(super) fn open_ir_artifact_file_inner(
    path: &ArtifactPath,
    regular_text: bool,
) -> Result<File, IrArtifactOpenError> {
    let file = if regular_text {
        crate::artifact::open_regular_file(path.absolute(), false)
    } else {
        identity::open_ir_path_nonblocking(path.absolute())
    }
    .map_err(|error| {
        if path.snapshot_file_identity.is_some()
            && matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        {
            IrArtifactOpenError::Revalidation(format!(
                "{} path {} changed identity during generation: {error}",
                path.argument,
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
        let opened_file_identity = identity::opened_file_identity(&file, path.absolute())
            .map_err(IrArtifactOpenError::Revalidation)?;
        if path.snapshot_file_identity.as_ref() == Some(&opened_file_identity) {
            path.require_snapshot_pin()
                .map_err(IrArtifactOpenError::Revalidation)?;
            Ok(file)
        } else {
            Err(IrArtifactOpenError::Revalidation(format!(
                "{} path {} changed identity during generation",
                path.argument,
                path.absolute().display()
            )))
        }
    } else {
        Err(IrArtifactOpenError::Revalidation(
            "the opened --ir artifact is not a regular file".to_owned(),
        ))
    }
}

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn open_ir_artifact_file(
    publication: &PublicationSession,
) -> Result<File, IrArtifactOpenError> {
    publication.open_ir()
}

fn delivery_receipt(
    kind: DeliveryKind,
    path: Option<&Path>,
    hash: String,
    bytes: usize,
    durability: DeliveryDurability,
) -> DeliveryReceipt {
    DeliveryReceipt {
        kind,
        path: path.map(Path::to_owned),
        hash,
        bytes,
        durability,
    }
}

pub(super) fn unsupported_durability_failure(
    policy: PublicationPolicy,
    kind: DeliveryKind,
    path: &Path,
) -> Option<OperationFailure> {
    if !matches!(policy, PublicationPolicy::Cli) {
        return None;
    }
    let (code, label) = match kind {
        DeliveryKind::OutputFile => (OperationCode::OutputDurabilityFailed, "Output"),
        DeliveryKind::Report => (OperationCode::ReportDurabilityFailed, "Report"),
        DeliveryKind::StandardOutput => return None,
    };
    Some(OperationFailure::new(
        code,
        format!(
            "{label} {} was published, but parent directory synchronization is unsupported on this platform",
            path.display()
        ),
    ))
}

pub(super) fn output_attempt(
    policy: PublicationPolicy,
    path: &Path,
    artifact: &TextArtifact,
    result: Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure>,
    write_code: OperationCode,
    uncertain_code: OperationCode,
    durability_code: OperationCode,
) -> PublicationAttempt {
    output_attempt_for_update(
        policy,
        path,
        artifact,
        result,
        write_code,
        uncertain_code,
        durability_code,
        ArtifactUpdate::Replaced,
    )
}

#[expect(clippy::too_many_arguments)]
pub(super) fn output_attempt_for_update(
    policy: PublicationPolicy,
    path: &Path,
    artifact: &TextArtifact,
    result: Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure>,
    write_code: OperationCode,
    uncertain_code: OperationCode,
    durability_code: OperationCode,
    update: ArtifactUpdate,
) -> PublicationAttempt {
    let delivered = match update {
        ArtifactUpdate::Replaced => "was published",
        ArtifactUpdate::Unchanged => "was already current",
    };
    let pending = || DeliveryState::pending(DeliveryKind::OutputFile, Some(path.to_owned()));
    match result {
        Ok(receipt) => match receipt.durability {
            ArtifactDurability::DirectorySynchronized => PublicationAttempt {
                delivery: DeliveryState::Published(delivery_receipt(
                    DeliveryKind::OutputFile,
                    Some(path),
                    artifact.hash(),
                    artifact.len(),
                    DeliveryDurability::DirectorySynchronized,
                )),
                failure: None,
            },
            ArtifactDurability::PlatformUnsupported => PublicationAttempt {
                delivery: DeliveryState::Published(delivery_receipt(
                    DeliveryKind::OutputFile,
                    Some(path),
                    artifact.hash(),
                    artifact.len(),
                    DeliveryDurability::PlatformUnsupported,
                )),
                failure: unsupported_durability_failure(policy, DeliveryKind::OutputFile, path)
                    .map(|mut failure| {
                        if update == ArtifactUpdate::Unchanged {
                            failure.message = format!("Output {} {delivered}, but parent directory synchronization is unsupported on this platform", path.display());
                        }
                        failure
                    }),
            },
            ArtifactDurability::DirectorySyncFailed(error) => {
                let message = format!(
                    "Output {} {delivered}, but parent directory synchronization failed: {error}",
                    path.display()
                );
                PublicationAttempt {
                    delivery: DeliveryState::Published(delivery_receipt(
                        DeliveryKind::OutputFile,
                        Some(path),
                        artifact.hash(),
                        artifact.len(),
                        DeliveryDurability::DirectorySyncFailed {
                            message: error.to_string(),
                        },
                    )),
                    failure: Some(OperationFailure::new(durability_code, message)),
                }
            }
        },
        Err(ArtifactWriteFailure::NotPublished(error)) => PublicationAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                write_code,
                match update {
                    ArtifactUpdate::Replaced => format!("Failed to write to file {}: {error}", path.display()),
                    ArtifactUpdate::Unchanged => format!("Failed to synchronize current file {}: {error}", path.display()),
                },
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!("Output {} may have been published: {error}", path.display());
            PublicationAttempt {
                delivery: DeliveryState::PossiblyPublished {
                    kind: DeliveryKind::OutputFile,
                    path: Some(path.to_owned()),
                    staged_path: Some(staged_path),
                    message: message.clone(),
                },
                failure: Some(OperationFailure::new(uncertain_code, message)),
            }
        }
    }
}

#[doc(hidden)]
pub(super) fn publish_report_inner(
    policy: PublicationPolicy,
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
    recovery: bool,
) -> ReportWriteAttempt {
    let Some(path) = artifact_paths.report.as_ref() else {
        return PublicationAttempt {
            delivery: DeliveryState::NotRequested,
            failure: None,
        };
    };
    let pending = || DeliveryState::pending(DeliveryKind::Report, Some(path.resolved().to_owned()));
    let report_json = match serde_json::to_string_pretty(report) {
        Ok(report_json) => report_json,
        Err(error) => {
            return PublicationAttempt {
                delivery: pending(),
                failure: Some(OperationFailure::new(
                    OperationCode::ReportSerializationFailed,
                    format!("Failed to serialize generation report: {error}"),
                )),
            };
        }
    };
    let revalidation = if recovery {
        artifact_paths.revalidate_report_for_recovery()
    } else {
        artifact_paths.revalidate()
    };
    if let Err(error) = revalidation {
        return PublicationAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                OperationCode::ArtifactRevalidationFailed,
                error,
            )),
        };
    }

    tracing::debug!(
        path = %path.resolved().display(),
        diagnostics = report.diagnostics.len(),
        outputs = report.outputs.len(),
        recovery,
        "writing generation report"
    );
    let artifact = TextArtifact::new(report_json);
    let write_result = write_report_artifact(&artifact, path.resolved());
    let identity = |durability| {
        delivery_receipt(
            DeliveryKind::Report,
            Some(path.resolved()),
            artifact.hash(),
            artifact.len(),
            durability,
        )
    };
    match write_result {
        Ok(receipt) => match receipt.durability {
            ArtifactDurability::DirectorySynchronized => PublicationAttempt {
                delivery: DeliveryState::Published(identity(
                    DeliveryDurability::DirectorySynchronized,
                )),
                failure: None,
            },
            ArtifactDurability::PlatformUnsupported => PublicationAttempt {
                delivery: DeliveryState::Published(identity(
                    DeliveryDurability::PlatformUnsupported,
                )),
                failure: unsupported_durability_failure(
                    policy,
                    DeliveryKind::Report,
                    path.resolved(),
                ),
            },
            ArtifactDurability::DirectorySyncFailed(error) => {
                let message = format!(
                    "Report {} was published, but parent directory synchronization failed: {error}",
                    path.resolved().display()
                );
                PublicationAttempt {
                    delivery: DeliveryState::Published(identity(
                        DeliveryDurability::DirectorySyncFailed {
                            message: error.to_string(),
                        },
                    )),
                    failure: Some(OperationFailure::new(
                        OperationCode::ReportDurabilityFailed,
                        message,
                    )),
                }
            }
        },
        Err(ArtifactWriteFailure::NotPublished(error)) => PublicationAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                OperationCode::ReportWriteFailed,
                format!(
                    "Failed to write report {}: {error}",
                    path.resolved().display()
                ),
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!(
                "Report {} may have been published: {error}",
                path.resolved().display()
            );
            PublicationAttempt {
                delivery: DeliveryState::PossiblyPublished {
                    kind: DeliveryKind::Report,
                    path: Some(path.resolved().to_owned()),
                    staged_path: Some(staged_path),
                    message: message.clone(),
                },
                failure: Some(OperationFailure::new(
                    OperationCode::ReportPublicationUncertain,
                    message,
                )),
            }
        }
    }
}

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn publish_report(
    publication: &PublicationSession,
    report: &GenerationReport,
    recovery: bool,
) -> ReportWriteAttempt {
    publish_report_inner(publication.policy, &publication.paths, report, recovery)
}
