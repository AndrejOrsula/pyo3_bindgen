use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::super::Projector;
use crate::annotation::AnnotationFacts;
use crate::resource::{BudgetTracker, meter_trace};
use crate::{GenerationBudget, PyBindgenError, ResourceKind, ResourcePhase};

struct ResetWallFailure;

impl Drop for ResetWallFailure {
    fn drop(&mut self) {
        meter_trace::inject_wall_failure(None);
    }
}

#[test]
fn reservations_stop_at_periodic_wall_checkpoints() {
    type Case = (usize, usize);
    let cases: [Case; 2] = [(1, 128), (2, 256)];
    for (checkpoint_ordinal, failure_visit) in cases {
        // Inject an exceeded wall budget at the requested checkpoint, without
        // sleeping or relying on the resolution of the platform's real clock.
        let _reset = ResetWallFailure;
        meter_trace::inject_wall_failure(Some(checkpoint_ordinal));
        let budget = BudgetTracker::new(GenerationBudget {
            max_wall_time: Duration::MAX,
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        });
        let facts = AnnotationFacts::default();
        let enum_value_entries = BTreeMap::new();
        let enum_value_observations = BTreeMap::new();
        let mut projector = Projector {
            facts: &facts,
            include_docs: false,
            typed_numpy: false,
            classes: BTreeMap::new(),
            class_modules: BTreeMap::new(),
            annotation_imports: BTreeMap::new(),
            nominal_paths: BTreeSet::new(),
            losses: BTreeSet::new(),
            discovery_complete: true,
            acquisition_observations: BTreeMap::new(),
            budget: &budget,
            nodes: 0,
            metadata_nodes: 0,
            visits: 0,
            represented_overloads: BTreeSet::new(),
            async_metadata_sites: BTreeSet::new(),
            emitted_async_sites: BTreeMap::new(),
            enum_value_entries: &enum_value_entries,
            enum_value_observations: &enum_value_observations,
            enum_alias_identity: false,
            enum_alias_paths: BTreeMap::new(),
            nested_owners: None,
            nested_class_scopes: None,
        };
        for visit in 1..failure_visit {
            let result = projector.reserve(1);
            assert!(
                result.is_ok(),
                "reservation {visit} failed early: {result:?}"
            );
            assert_eq!(projector.nodes, visit);
        }
        let error = projector
            .reserve(1)
            .expect_err("reservation at the checkpoint must propagate the exceeded wall budget");
        assert!(matches!(
            error,
            PyBindgenError::ResourceLimitExceeded(detail)
                if detail.kind == ResourceKind::WallTime
                    && detail.phase == ResourcePhase::Normalization
                    && detail.limit == Duration::MAX.as_nanos()
                    && detail.observed > detail.limit
        ));
        assert_eq!(projector.nodes, failure_visit - 1);
    }
}
