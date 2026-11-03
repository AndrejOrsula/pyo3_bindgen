//! CLI adapter for the engine-owned typed publication outcomes and the facade-owned exit classes.

pub use pyo3_bindgen::publication::{ExitClass, OperationCode, OperationFailure, RunFailure};
pub use pyo3_bindgen::{
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, RunOutcome, RunState,
};

use pyo3_bindgen::publication::{Outcome, Session};

pub(crate) enum ProducerRun {
    Delivery(Outcome),
    // The session ended before any output attempt, so delivery uncertainty does not apply.
    BeforeDelivery { code: &'static str, message: String },
}

impl From<Outcome> for ProducerRun {
    fn from(delivery: Outcome) -> Self {
        Self::Delivery(delivery)
    }
}

impl ProducerRun {
    pub(crate) fn failure(session: Session, code: &'static str, message: String) -> Self {
        drop(session);
        Self::BeforeDelivery { code, message }
    }

    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Delivery(outcome) => outcome
                .failure()
                .map_or("ok", |failure| failure.primary.code.as_str()),
            Self::BeforeDelivery { code, .. } => code,
        }
    }

    pub(crate) fn exit_class(&self) -> ExitClass {
        match self {
            Self::Delivery(outcome) => outcome.exit_class(),
            Self::BeforeDelivery { .. } => ExitClass::Failure,
        }
    }

    pub(crate) fn message(&self) -> Option<&str> {
        match self {
            Self::Delivery(outcome) => outcome
                .failure()
                .map(|failure| failure.primary.message.as_str()),
            Self::BeforeDelivery { message, .. } => Some(message),
        }
    }

    pub(crate) fn related(&self) -> &[OperationFailure] {
        match self {
            Self::Delivery(outcome) => outcome
                .failure()
                .map_or(&[], |failure| failure.related.as_slice()),
            Self::BeforeDelivery { .. } => &[],
        }
    }
}
