//! Semantic-manifest delivery without extending legacy exhaustive outcome types.

use super::identity::ArtifactPaths;
use super::outcome::{DeliveryDurability, OperationCode, OperationFailure};
use super::session::{PublicationPlan, PublicationPolicy, PublicationSession};
use super::writers::ArtifactTarget;
use crate::artifact::{ArtifactDurability, ArtifactStatus, ArtifactWriteFailure, TextArtifact};
use std::fmt::{Display, Formatter};
use std::path::{Path, PathBuf};
use std::{error, fmt};

/// Extensible failure categories for coordinated semantic delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SemanticOperationCode {
    /// An existing operation category, including path revalidation or primary output failure.
    Operation(OperationCode),
    /// An optional analysis JSON failure in the same publication session.
    Analysis(super::AnalysisOperationCode),
    /// Verifying the existing semantic manifest failed.
    CheckFailed,
    /// Writing the semantic manifest failed before it became visible.
    WriteFailed,
    /// The semantic manifest may or may not have been published.
    PublicationUncertain,
    /// The semantic manifest is visible but its durability could not be confirmed.
    DurabilityFailed,
}

impl SemanticOperationCode {
    /// Stable machine-readable operation code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operation(code) => code.as_str(),
            Self::Analysis(code) => code.as_str(),
            Self::CheckFailed => "semantic_manifest_check_failed",
            Self::WriteFailed => "semantic_manifest_write_failed",
            Self::PublicationUncertain => "semantic_manifest_publication_uncertain",
            Self::DurabilityFailed => "semantic_manifest_durability_failed",
        }
    }

    /// Coarse compatibility category; the legacy enum cannot identify semantic delivery.
    #[must_use]
    pub const fn legacy_code(self) -> OperationCode {
        match self {
            Self::Operation(code) => code,
            Self::Analysis(code) => code.legacy_code(),
            Self::CheckFailed => OperationCode::OutputCheckFailed,
            Self::WriteFailed => OperationCode::OutputWriteFailed,
            Self::PublicationUncertain => OperationCode::OutputPublicationUncertain,
            Self::DurabilityFailed => OperationCode::OutputDurabilityFailed,
        }
    }
}

/// A typed operation failure retained by a semantic publication attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticOperationFailure {
    code: SemanticOperationCode,
    message: String,
}

impl SemanticOperationFailure {
    /// Creates a failure from an operation code and a human-readable message.
    pub fn new(code: SemanticOperationCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    /// Returns the typed operation code of this failure.
    #[must_use]
    pub const fn code(&self) -> SemanticOperationCode {
        self.code
    }
    /// Returns the human-readable message describing this failure.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
    /// Preserve the message while reducing semantic-specific codes to legacy output categories.
    #[must_use]
    pub fn into_legacy_failure(self) -> OperationFailure {
        OperationFailure::new(self.code.legacy_code(), self.message)
    }
}

impl From<OperationFailure> for SemanticOperationFailure {
    fn from(failure: OperationFailure) -> Self {
        Self::new(
            SemanticOperationCode::Operation(failure.code),
            failure.message,
        )
    }
}

impl From<super::AnalysisOperationFailure> for SemanticOperationFailure {
    fn from(failure: super::AnalysisOperationFailure) -> Self {
        Self::new(
            SemanticOperationCode::Analysis(failure.code()),
            failure.message(),
        )
    }
}

impl Display for SemanticOperationFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl error::Error for SemanticOperationFailure {}

/// Content and durability of verified or visibly delivered semantic bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticDeliveryReceipt {
    path: PathBuf,
    hash: String,
    bytes: usize,
    durability: DeliveryDurability,
}

impl SemanticDeliveryReceipt {
    /// Returns the destination path of the semantic manifest.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Ordinary artifact hash, separate from the JSON's SHA-256 association with Rust.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }
    /// Returns the size of the semantic manifest in bytes.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
    /// Returns the durability level reached by the semantic delivery.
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

/// Complete known state of the independently requested semantic delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SemanticDeliveryState {
    /// No semantic delivery was requested.
    NotRequested,
    /// The semantic manifest was requested but nothing was published.
    NotPublished {
        /// Destination path of the semantic manifest.
        path: PathBuf,
    },
    /// The existing semantic manifest matched the expected bytes and was left unchanged.
    Verified(SemanticDeliveryReceipt),
    /// The semantic manifest was written and is visible at its destination.
    Published(SemanticDeliveryReceipt),
    /// The semantic manifest may be visible, but publication could not be confirmed.
    PossiblyPublished {
        /// Destination path of the semantic manifest.
        path: PathBuf,
        /// Path of the staged file that may still hold the manifest bytes.
        staged_path: PathBuf,
        /// Human-readable description of why publication is uncertain.
        message: String,
    },
}

/// One semantic attempt, including any visible receipt on a durability failure.
#[derive(Debug)]
#[must_use = "semantic publication attempts carry delivery state and failures"]
pub struct SemanticPublicationAttempt {
    delivery: SemanticDeliveryState,
    failure: Option<SemanticOperationFailure>,
}

impl SemanticPublicationAttempt {
    /// Returns the known delivery state of the semantic manifest.
    #[must_use]
    pub const fn delivery(&self) -> &SemanticDeliveryState {
        &self.delivery
    }
    /// Returns the failure retained by this attempt, if any.
    #[must_use]
    pub const fn failure(&self) -> Option<&SemanticOperationFailure> {
        self.failure.as_ref()
    }
    /// Splits this attempt into its delivery state and optional failure.
    #[must_use]
    pub fn into_parts(self) -> (SemanticDeliveryState, Option<SemanticOperationFailure>) {
        (self.delivery, self.failure)
    }
}

impl PublicationPlan {
    /// Freeze IR/Rust/report/semantic and optional analysis identities together for CLI-policy delivery.
    /// The existing codegen policy permits only its single Rust output.
    ///
    /// # Errors
    ///
    /// The error reports a publication policy, identity, or filesystem validation failure.
    pub fn snapshot_with_semantic(
        policy: PublicationPolicy,
        ir: Option<&Path>,
        output: Option<&Path>,
        report: Option<&Path>,
        semantic: &Path,
        analysis: Option<&Path>,
    ) -> Result<Self, String> {
        if !matches!(policy, PublicationPolicy::Cli) {
            return Err("semantic publication requires CLI publication policy".to_owned());
        }
        Ok(Self {
            policy,
            paths: ArtifactPaths::snapshot_all(ir, output, report, analysis, Some(semantic))?,
        })
    }
}

impl PublicationSession {
    /// Check the semantic manifest under all session locks and identity checks.
    /// Retain a verified receipt only when current bytes also satisfy caller policy.
    ///
    /// # Errors
    ///
    /// The error reports a publication policy, identity, or filesystem validation failure.
    pub fn check_semantic(
        &self,
        artifact: &TextArtifact,
        accepted: bool,
    ) -> Result<(ArtifactStatus, SemanticDeliveryState), SemanticOperationFailure> {
        let path = self.paths.semantic.as_ref().ok_or_else(no_semantic_path)?;
        self.revalidate().map_err(revalidation_failure)?;
        let status = artifact.check(path.resolved()).map_err(|error| {
            SemanticOperationFailure::new(SemanticOperationCode::CheckFailed, error.to_string())
        })?;
        let state = if accepted && status == ArtifactStatus::Current {
            SemanticDeliveryState::Verified(SemanticDeliveryReceipt::new(
                path.resolved(),
                artifact,
                DeliveryDurability::NotApplicable,
            ))
        } else {
            SemanticDeliveryState::NotPublished {
                path: path.resolved().to_owned(),
            }
        };
        Ok((status, state))
    }

    /// Publish the semantic manifest using the session's complete lock and identity set.
    /// Higher-level facade sessions enforce ordering and pairing with the Rust artifact.
    pub fn publish_semantic(&self, artifact: &TextArtifact) -> SemanticPublicationAttempt {
        let span = tracing::info_span!(
            "pyo3_bindgen.publication.semantic",
            operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = "semantic",
        );
        let _entered = span.enter();
        let Some(path) = self.paths.semantic.as_ref() else {
            return SemanticPublicationAttempt {
                delivery: SemanticDeliveryState::NotRequested,
                failure: Some(no_semantic_path()),
            };
        };
        if let Err(error) = self.revalidate() {
            return SemanticPublicationAttempt {
                delivery: SemanticDeliveryState::NotPublished {
                    path: path.resolved().to_owned(),
                },
                failure: Some(revalidation_failure(error)),
            };
        }
        let attempt = semantic_attempt(
            path.resolved(),
            artifact,
            ArtifactTarget::SemanticManifest.write(artifact, path.resolved()),
        );
        if let SemanticDeliveryState::Published(receipt) = &attempt.delivery {
            tracing::info!(
                operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
                target_kind = "semantic",
                outcome = if attempt.failure.is_none() {
                    "published"
                } else {
                    "partially_published"
                },
                bytes = receipt.bytes,
                hash = receipt.hash.as_str(),
                durability = receipt.durability.as_str(),
                "semantic publication completed"
            );
        }
        attempt
    }
}

fn no_semantic_path() -> SemanticOperationFailure {
    OperationFailure::new(
        OperationCode::InvalidArguments,
        "publication request has no semantic path",
    )
    .into()
}

fn revalidation_failure(message: String) -> SemanticOperationFailure {
    OperationFailure::new(OperationCode::ArtifactRevalidationFailed, message).into()
}

fn semantic_attempt(
    path: &Path,
    artifact: &TextArtifact,
    result: Result<crate::ArtifactWriteReceipt, ArtifactWriteFailure>,
) -> SemanticPublicationAttempt {
    match result {
        Ok(receipt) => {
            let (durability, message) = match receipt.durability {
                ArtifactDurability::DirectorySynchronized => {
                    (DeliveryDurability::DirectorySynchronized, None)
                }
                ArtifactDurability::PlatformUnsupported => (
                    DeliveryDurability::PlatformUnsupported,
                    Some(format!(
                        "Semantic {} was published, but parent directory synchronization is unsupported on this platform",
                        path.display()
                    )),
                ),
                ArtifactDurability::DirectorySyncFailed(error) => (
                    DeliveryDurability::DirectorySyncFailed {
                        message: error.to_string(),
                    },
                    Some(format!(
                        "Semantic {} was published, but parent directory synchronization failed: {error}",
                        path.display()
                    )),
                ),
            };
            SemanticPublicationAttempt {
                delivery: SemanticDeliveryState::Published(SemanticDeliveryReceipt::new(
                    path, artifact, durability,
                )),
                failure: message.map(|message| {
                    SemanticOperationFailure::new(SemanticOperationCode::DurabilityFailed, message)
                }),
            }
        }
        Err(ArtifactWriteFailure::NotPublished(error)) => SemanticPublicationAttempt {
            delivery: SemanticDeliveryState::NotPublished {
                path: path.to_owned(),
            },
            failure: Some(SemanticOperationFailure::new(
                SemanticOperationCode::WriteFailed,
                format!("Failed to write semantic {}: {error}", path.display()),
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!(
                "Semantic {} may have been published: {error}",
                path.display()
            );
            SemanticPublicationAttempt {
                delivery: SemanticDeliveryState::PossiblyPublished {
                    path: path.to_owned(),
                    staged_path,
                    message: message.clone(),
                },
                failure: Some(SemanticOperationFailure::new(
                    SemanticOperationCode::PublicationUncertain,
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
        let target = Path::new("semantic.json");
        let staged = PathBuf::from("retained-stage.tmp");
        let attempt = semantic_attempt(
            target,
            &TextArtifact::new("{}\n"),
            Err(ArtifactWriteFailure::PossiblyPublished {
                error: io::Error::other("replacement outcome unknown"),
                staged_path: staged.clone(),
            }),
        );
        let (delivery, failure) = attempt.into_parts();
        let SemanticDeliveryState::PossiblyPublished {
            path,
            staged_path,
            message,
        } = delivery
        else {
            panic!("uncertain replacement was treated as a known delivery");
        };
        assert_eq!(path, target);
        assert_eq!(staged_path, staged);
        let failure = failure.expect("uncertain replacement must retain a failure");
        assert_eq!(
            failure.code().as_str(),
            "semantic_manifest_publication_uncertain"
        );
        assert_eq!(failure.message(), message);
        let legacy = failure.into_legacy_failure();
        assert_eq!(legacy.code, OperationCode::OutputPublicationUncertain);
        assert_eq!(legacy.message, message);
    }
}
