//! Command exit classification owned by the facade.
//!
//! The engine reports typed publication outcomes; mapping them to a process exit class is
//! command policy and stays here.

use super::engine::{OperationCode, RunOutcome};

/// Stable process exit classes used by the command-facing publication boundary.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitClass {
    Success = 0,
    Failure = 1,
    Usage = 2,
    PartialPublication = 3,
}

impl ExitClass {
    #[doc(hidden)]
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

impl From<&RunOutcome> for ExitClass {
    fn from(outcome: &RunOutcome) -> Self {
        match outcome {
            RunOutcome::Success { .. } => Self::Success,
            RunOutcome::Failure { failure, .. }
                if matches!(failure.primary.code, OperationCode::InvalidArguments) =>
            {
                Self::Usage
            }
            RunOutcome::Failure { .. } => Self::Failure,
            RunOutcome::PartialSuccess { .. } => Self::PartialPublication,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ExitClass;
    use crate::publication::engine::{
        DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, OperationCode,
        OperationFailure, RunFailure, RunOutcome, RunState,
    };
    use std::path::PathBuf;

    #[test]
    fn unsupported_report_durability_classifies_as_partial_publication() {
        let state = RunState::new(
            DeliveryState::NotRequested,
            DeliveryState::Published(DeliveryReceipt {
                kind: DeliveryKind::Report,
                path: Some(PathBuf::from("report.json")),
                hash: "fnv1a64:0000000000000000".to_owned(),
                bytes: 0,
                durability: DeliveryDurability::PlatformUnsupported,
            }),
        );
        let outcome = RunOutcome::failed(
            RunFailure::new(OperationFailure::new(
                OperationCode::ReportDurabilityFailed,
                "report durability unsupported",
            )),
            state,
        );

        assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
        assert!(matches!(outcome, RunOutcome::PartialSuccess { .. }));
    }
}
