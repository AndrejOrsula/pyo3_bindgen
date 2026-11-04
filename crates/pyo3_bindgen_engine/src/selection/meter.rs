//! Private accounting for the derived selection model.
//!
//! The source graph and the selected closure are derived copies of the already validated
//! generation model.  They therefore use the operation's existing model-node limit, while
//! keeping a separate counter so ordinary normalization and selection cannot accidentally share
//! an observed shape.  This module deliberately has no public budget surface.

use crate::PyBindgenError;
use crate::resource::{
    BudgetTracker, ResourceKind, ResourceLimitExceeded, ResourceMeasurementUnavailable,
    ResourcePhase,
};

/// A typed private selection accounting failure.
///
/// The two public resource failures are carried losslessly so callers can report the same
/// native error they would have received at an ordinary generation boundary.  `Other` is only a
/// defensive carrier for a future tracker error; the current tracker seams return one of the
/// first two variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SelectionResourceError {
    Limit(ResourceLimitExceeded),
    MeasurementUnavailable(ResourceMeasurementUnavailable),
    Other(String),
}

impl SelectionResourceError {
    pub(crate) fn into_generation(self) -> PyBindgenError {
        match self {
            Self::Limit(error) => PyBindgenError::ResourceLimitExceeded(error),
            Self::MeasurementUnavailable(error) => {
                PyBindgenError::ResourceMeasurementUnavailable(error)
            }
            Self::Other(error) => PyBindgenError::CodegenError(error),
        }
    }
}

impl From<PyBindgenError> for SelectionResourceError {
    fn from(error: PyBindgenError) -> Self {
        match error {
            PyBindgenError::ResourceLimitExceeded(error) => Self::Limit(error),
            PyBindgenError::ResourceMeasurementUnavailable(error) => {
                Self::MeasurementUnavailable(error)
            }
            error => Self::Other(error.to_string()),
        }
    }
}

impl From<SelectionResourceError> for PyBindgenError {
    fn from(error: SelectionResourceError) -> Self {
        error.into_generation()
    }
}

/// Counts derived selection model nodes and provides cooperative operation checkpoints.
pub(crate) struct SelectionMeter<'a> {
    tracker: Option<&'a BudgetTracker>,
    phase: ResourcePhase,
    nodes: usize,
    visits: usize,
}

impl<'a> SelectionMeter<'a> {
    /// Start metering selection against an existing operation tracker.
    pub(crate) fn new(tracker: &'a BudgetTracker, phase: ResourcePhase) -> Self {
        Self {
            tracker: Some(tracker),
            phase,
            nodes: 0,
            visits: 0,
        }
    }

    /// Construct the compatibility meter used by the historical pure test helpers.
    #[cfg(test)]
    pub(crate) fn unbounded() -> Self {
        Self {
            tracker: None,
            phase: ResourcePhase::Emission,
            nodes: 0,
            visits: 0,
        }
    }

    /// Number of derived model nodes charged so far.
    pub(crate) const fn nodes(&self) -> usize {
        self.nodes
    }

    /// Charge a future allocation or shape entry before it is created.
    pub(crate) fn charge(&mut self, amount: usize) -> Result<(), SelectionResourceError> {
        #[cfg(test)]
        crate::resource::meter_trace::record(|| format!("selection.charge {amount}"));
        let Some(next) = self.nodes.checked_add(amount) else {
            return Err(self.limit_failure(u128::MAX));
        };
        if let Some(tracker) = self.tracker {
            tracker
                .check_whole_resource(ResourceKind::ModelNodes, self.phase, next as u128)
                .map_err(SelectionResourceError::from)?;
        }
        self.nodes = next;
        Ok(())
    }

    /// Return the typed failure used when a shape calculation itself overflows.
    pub(crate) fn overflow(&self) -> SelectionResourceError {
        self.limit_failure(u128::MAX)
    }

    /// Record one traversal visit and checkpoint every 128 visits.
    pub(crate) fn visit(&mut self) -> Result<(), SelectionResourceError> {
        #[cfg(test)]
        crate::resource::meter_trace::record(|| "selection.visit".to_owned());
        self.charge(1)?;
        let Some(visits) = self.visits.checked_add(1) else {
            return Err(self.overflow());
        };
        self.visits = visits;
        if self.visits % 128 == 0 {
            self.checkpoint()?;
        }
        Ok(())
    }

    /// Check wall time and peak RSS at a traversal boundary.
    pub(crate) fn checkpoint(&self) -> Result<(), SelectionResourceError> {
        #[cfg(test)]
        crate::resource::meter_trace::record(|| "selection.checkpoint".to_owned());
        let Some(tracker) = self.tracker else {
            return Ok(());
        };
        tracker
            .checkpoint_wall(self.phase)
            .map_err(SelectionResourceError::from)?;
        tracker
            .checkpoint_peak_rss_delta(self.phase)
            .map_err(SelectionResourceError::from)
    }

    /// Entry checkpoint for a metered selection operation.
    pub(crate) fn entry(&self) -> Result<(), SelectionResourceError> {
        #[cfg(test)]
        crate::resource::meter_trace::record(|| "selection.entry".to_owned());
        self.checkpoint()
    }

    /// Exit checkpoint for a metered selection operation.
    pub(crate) fn exit(&self) -> Result<(), SelectionResourceError> {
        #[cfg(test)]
        crate::resource::meter_trace::record(|| "selection.exit".to_owned());
        self.checkpoint()
    }

    fn limit_failure(&self, observed: u128) -> SelectionResourceError {
        let limit = self
            .tracker
            .and_then(|tracker| {
                tracker
                    .check_whole_resource(ResourceKind::ModelNodes, self.phase, observed)
                    .err()
            })
            .map(|error| match error {
                PyBindgenError::ResourceLimitExceeded(error) => error,
                PyBindgenError::ResourceMeasurementUnavailable(error) => ResourceLimitExceeded {
                    kind: error.kind,
                    phase: error.phase,
                    observed,
                    limit: error.limit,
                },
                _error => ResourceLimitExceeded {
                    kind: ResourceKind::ModelNodes,
                    phase: self.phase,
                    observed,
                    limit: usize::MAX as u128,
                },
            });
        SelectionResourceError::Limit(limit.unwrap_or(ResourceLimitExceeded {
            kind: ResourceKind::ModelNodes,
            phase: self.phase,
            observed,
            limit: usize::MAX as u128,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GenerationBudget;
    use std::time::Duration;

    fn budget(max_model_nodes: usize) -> GenerationBudget {
        GenerationBudget {
            max_model_nodes,
            max_wall_time: Duration::from_secs(30),
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        }
    }

    #[test]
    fn model_node_limit_is_inclusive_and_rejects_plus_one() {
        let tracker = BudgetTracker::new(budget(1));
        let mut meter = SelectionMeter::new(&tracker, ResourcePhase::Emission);
        meter.charge(1).unwrap();
        let error = meter.charge(1).unwrap_err();
        assert!(matches!(
            error,
            SelectionResourceError::Limit(ResourceLimitExceeded {
                kind: ResourceKind::ModelNodes,
                observed: 2,
                limit: 1,
                ..
            })
        ));
    }

    #[test]
    fn zero_limit_rejects_one_but_accepts_zero() {
        let tracker = BudgetTracker::new(budget(0));
        let mut meter = SelectionMeter::new(&tracker, ResourcePhase::Emission);
        meter.charge(0).unwrap();
        assert!(matches!(
            meter.charge(1),
            Err(SelectionResourceError::Limit(ResourceLimitExceeded {
                observed: 1,
                limit: 0,
                ..
            }))
        ));
    }

    #[test]
    fn checked_counter_overflow_is_a_typed_rejection() {
        let mut meter = SelectionMeter::unbounded();
        meter.nodes = usize::MAX;
        assert!(matches!(
            meter.charge(1),
            Err(SelectionResourceError::Limit(ResourceLimitExceeded {
                kind: ResourceKind::ModelNodes,
                observed: u128::MAX,
                ..
            }))
        ));
    }
}
