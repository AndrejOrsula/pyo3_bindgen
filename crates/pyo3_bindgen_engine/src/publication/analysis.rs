//! Fourth-artifact delivery without extending legacy exhaustive outcome types.

use super::identity::ArtifactPaths;
use super::outcome::{DeliveryDurability, OperationCode, OperationFailure};
use super::session::{PublicationPlan, PublicationPolicy, PublicationSession};
use super::writers::ArtifactTarget;
use crate::artifact::{ArtifactDurability, ArtifactStatus, ArtifactWriteFailure, TextArtifact};
use std::fmt::{Display, Formatter};
use std::path::{Path, PathBuf};
use std::{error, fmt};

/// Extensible failure categories for coordinated analysis delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnalysisOperationCode {
    /// An existing operation category, including path revalidation or primary output failure.
    Operation(OperationCode),
    /// Verifying the existing analysis artifact failed.
    CheckFailed,
    /// Writing the analysis artifact failed before it became visible.
    WriteFailed,
    /// The analysis artifact may or may not have been published.
    PublicationUncertain,
    /// The analysis artifact is visible but its durability could not be confirmed.
    DurabilityFailed,
}

impl AnalysisOperationCode {
    /// Stable machine-readable operation code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operation(code) => code.as_str(),
            Self::CheckFailed => "analysis_check_failed",
            Self::WriteFailed => "analysis_write_failed",
            Self::PublicationUncertain => "analysis_publication_uncertain",
            Self::DurabilityFailed => "analysis_durability_failed",
        }
    }

    /// Coarse compatibility category; the legacy enum cannot identify analysis delivery.
    #[must_use]
    pub const fn legacy_code(self) -> OperationCode {
        match self {
            Self::Operation(code) => code,
            Self::CheckFailed => OperationCode::OutputCheckFailed,
            Self::WriteFailed => OperationCode::OutputWriteFailed,
            Self::PublicationUncertain => OperationCode::OutputPublicationUncertain,
            Self::DurabilityFailed => OperationCode::OutputDurabilityFailed,
        }
    }
}

/// A typed operation failure retained by an analysis publication attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisOperationFailure {
    code: AnalysisOperationCode,
    message: String,
}

impl AnalysisOperationFailure {
    /// Creates a failure from an operation code and a human-readable message.
    pub fn new(code: AnalysisOperationCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    /// Returns the typed operation code of this failure.
    #[must_use]
    pub const fn code(&self) -> AnalysisOperationCode {
        self.code
    }
    /// Returns the human-readable message describing this failure.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
    /// Preserve the message while reducing analysis-specific codes to legacy output categories.
    #[must_use]
    pub fn into_legacy_failure(self) -> OperationFailure {
        OperationFailure::new(self.code.legacy_code(), self.message)
    }
}

impl From<OperationFailure> for AnalysisOperationFailure {
    fn from(failure: OperationFailure) -> Self {
        Self::new(
            AnalysisOperationCode::Operation(failure.code),
            failure.message,
        )
    }
}

impl Display for AnalysisOperationFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl error::Error for AnalysisOperationFailure {}

/// Content and durability of verified or visibly delivered analysis bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisDeliveryReceipt {
    path: PathBuf,
    hash: String,
    bytes: usize,
    durability: DeliveryDurability,
}

impl AnalysisDeliveryReceipt {
    /// Returns the destination path of the analysis artifact.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Ordinary artifact hash, separate from the JSON's SHA-256 association with Rust.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }
    /// Returns the size of the analysis artifact in bytes.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
    /// Returns the durability level reached by the analysis delivery.
    #[must_use]
    pub const fn durability(&self) -> &DeliveryDurability {
        &self.durability
    }

    fn new(path: &Path, artifact: &TextArtifact, durability: DeliveryDurability) -> Self {
        Self {
            path: path.to_owned(),
            hash: artifact.hash(),
            bytes: artifact.len(),
            durability,
        }
    }
}

/// Complete known state of the independently requested analysis delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnalysisDeliveryState {
    /// No analysis delivery was requested.
    NotRequested,
    /// The analysis artifact was requested but nothing was published.
    NotPublished {
        /// Destination path of the analysis artifact.
        path: PathBuf,
    },
    /// The existing analysis artifact matched the expected bytes and was left unchanged.
    Verified(AnalysisDeliveryReceipt),
    /// The analysis artifact was written and is visible at its destination.
    Published(AnalysisDeliveryReceipt),
    /// The analysis artifact may be visible, but publication could not be confirmed.
    PossiblyPublished {
        /// Destination path of the analysis artifact.
        path: PathBuf,
        /// Path of the staged file that may still hold the analysis bytes.
        staged_path: PathBuf,
        /// Human-readable description of why publication is uncertain.
        message: String,
    },
}

/// One analysis attempt, including any visible receipt on a durability failure.
#[must_use = "analysis publication attempts carry delivery state and failures"]
#[derive(Debug)]
pub struct AnalysisPublicationAttempt {
    delivery: AnalysisDeliveryState,
    failure: Option<AnalysisOperationFailure>,
}

impl AnalysisPublicationAttempt {
    /// Returns the known delivery state of the analysis artifact.
    #[must_use]
    pub const fn delivery(&self) -> &AnalysisDeliveryState {
        &self.delivery
    }
    /// Returns the failure retained by this attempt, if any.
    #[must_use]
    pub const fn failure(&self) -> Option<&AnalysisOperationFailure> {
        self.failure.as_ref()
    }
    /// Splits this attempt into its delivery state and optional failure.
    #[must_use]
    pub fn into_parts(self) -> (AnalysisDeliveryState, Option<AnalysisOperationFailure>) {
        (self.delivery, self.failure)
    }
}

impl PublicationPlan {
    /// Freeze IR/Rust/report/analysis identities together for CLI-policy delivery.
    /// The existing codegen policy permits only its single Rust output.
    ///
    /// # Errors
    ///
    /// The error reports a publication policy, identity, or filesystem validation failure.
    pub fn snapshot_with_analysis(
        policy: PublicationPolicy,
        ir: Option<&Path>,
        output: Option<&Path>,
        report: Option<&Path>,
        analysis: &Path,
    ) -> Result<Self, String> {
        if !matches!(policy, PublicationPolicy::Cli) {
            return Err("analysis publication requires CLI publication policy".to_owned());
        }
        Ok(Self {
            policy,
            paths: ArtifactPaths::snapshot_all(ir, output, report, Some(analysis), None)?,
        })
    }
}

impl PublicationSession {
    /// Check the analysis JSON under all session locks and identity checks.
    /// Retain a verified receipt only when current bytes also satisfy caller policy.
    ///
    /// # Errors
    ///
    /// The error reports a publication policy, identity, or filesystem validation failure.
    pub fn check_analysis(
        &self,
        artifact: &TextArtifact,
        accepted: bool,
    ) -> Result<(ArtifactStatus, AnalysisDeliveryState), AnalysisOperationFailure> {
        let path = self.paths.analysis.as_ref().ok_or_else(no_analysis_path)?;
        self.revalidate().map_err(revalidation_failure)?;
        let status = artifact.check(path.resolved()).map_err(|error| {
            AnalysisOperationFailure::new(AnalysisOperationCode::CheckFailed, error.to_string())
        })?;
        let state = if accepted && status == ArtifactStatus::Current {
            AnalysisDeliveryState::Verified(AnalysisDeliveryReceipt::new(
                path.resolved(),
                artifact,
                DeliveryDurability::NotApplicable,
            ))
        } else {
            AnalysisDeliveryState::NotPublished {
                path: path.resolved().to_owned(),
            }
        };
        Ok((status, state))
    }

    /// Publish the analysis JSON using the session's complete lock and identity set.
    /// Higher-level facade sessions enforce ordering and pairing with the Rust artifact.
    pub fn publish_analysis(&self, artifact: &TextArtifact) -> AnalysisPublicationAttempt {
        let span = tracing::info_span!(
            "pyo3_bindgen.publication.analysis",
            operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = "analysis",
        );
        let _entered = span.enter();
        let Some(path) = self.paths.analysis.as_ref() else {
            return AnalysisPublicationAttempt {
                delivery: AnalysisDeliveryState::NotRequested,
                failure: Some(no_analysis_path()),
            };
        };
        if let Err(error) = self.revalidate() {
            return AnalysisPublicationAttempt {
                delivery: AnalysisDeliveryState::NotPublished {
                    path: path.resolved().to_owned(),
                },
                failure: Some(revalidation_failure(error)),
            };
        }
        let attempt = analysis_attempt(
            path.resolved(),
            artifact,
            ArtifactTarget::Analysis.write(artifact, path.resolved()),
        );
        if let AnalysisDeliveryState::Published(receipt) = &attempt.delivery {
            tracing::info!(
                operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
                target_kind = "analysis",
                outcome = if attempt.failure.is_none() {
                    "published"
                } else {
                    "partially_published"
                },
                bytes = receipt.bytes,
                hash = receipt.hash.as_str(),
                durability = receipt.durability.as_str(),
                "analysis publication completed"
            );
        }
        attempt
    }
}

fn no_analysis_path() -> AnalysisOperationFailure {
    OperationFailure::new(
        OperationCode::InvalidArguments,
        "publication request has no analysis path",
    )
    .into()
}

fn revalidation_failure(message: String) -> AnalysisOperationFailure {
    OperationFailure::new(OperationCode::ArtifactRevalidationFailed, message).into()
}

fn analysis_attempt(
    path: &Path,
    artifact: &TextArtifact,
    result: Result<crate::ArtifactWriteReceipt, ArtifactWriteFailure>,
) -> AnalysisPublicationAttempt {
    match result {
        Ok(receipt) => {
            let (durability, message) = match receipt.durability {
                ArtifactDurability::DirectorySynchronized => {
                    (DeliveryDurability::DirectorySynchronized, None)
                }
                ArtifactDurability::PlatformUnsupported => (
                    DeliveryDurability::PlatformUnsupported,
                    Some(format!(
                        "Analysis {} was published, but parent directory synchronization is unsupported on this platform",
                        path.display()
                    )),
                ),
                ArtifactDurability::DirectorySyncFailed(error) => (
                    DeliveryDurability::DirectorySyncFailed {
                        message: error.to_string(),
                    },
                    Some(format!(
                        "Analysis {} was published, but parent directory synchronization failed: {error}",
                        path.display()
                    )),
                ),
            };
            AnalysisPublicationAttempt {
                delivery: AnalysisDeliveryState::Published(AnalysisDeliveryReceipt::new(
                    path, artifact, durability,
                )),
                failure: message.map(|message| {
                    AnalysisOperationFailure::new(AnalysisOperationCode::DurabilityFailed, message)
                }),
            }
        }
        Err(ArtifactWriteFailure::NotPublished(error)) => AnalysisPublicationAttempt {
            delivery: AnalysisDeliveryState::NotPublished {
                path: path.to_owned(),
            },
            failure: Some(AnalysisOperationFailure::new(
                AnalysisOperationCode::WriteFailed,
                format!("Failed to write analysis {}: {error}", path.display()),
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!(
                "Analysis {} may have been published: {error}",
                path.display()
            );
            AnalysisPublicationAttempt {
                delivery: AnalysisDeliveryState::PossiblyPublished {
                    path: path.to_owned(),
                    staged_path,
                    message: message.clone(),
                },
                failure: Some(AnalysisOperationFailure::new(
                    AnalysisOperationCode::PublicationUncertain,
                    message,
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn uncertain_replacement_retains_staged_path_without_claiming_a_receipt() {
        let target = Path::new("analysis.json");
        let staged = PathBuf::from("retained-stage.tmp");
        let attempt = analysis_attempt(
            target,
            &TextArtifact::new("{}\n"),
            Err(ArtifactWriteFailure::PossiblyPublished {
                error: io::Error::other("replacement outcome unknown"),
                staged_path: staged.clone(),
            }),
        );
        let (delivery, failure) = attempt.into_parts();
        let AnalysisDeliveryState::PossiblyPublished {
            path,
            staged_path,
            message,
        } = delivery
        else {
            panic!("uncertain replacement was treated as a known delivery");
        };
        assert_eq!(path, target);
        assert_eq!(staged_path, staged);
        let failure = failure.unwrap();
        assert_eq!(failure.code().as_str(), "analysis_publication_uncertain");
        assert_eq!(failure.message(), message);
        let legacy = failure.into_legacy_failure();
        assert_eq!(legacy.code, OperationCode::OutputPublicationUncertain);
        assert_eq!(legacy.message, message);
    }
}
