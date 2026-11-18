//! Exercise terminal telemetry through the public generation API. Only the OS
//! measurement failure is injected; the error and correlation are public outcomes.

use std::io::Write;
use std::sync::{Arc, Mutex};

use crate::resource::meter_trace;
use crate::{Codegen, GenerationBudget, PyBindgenError, ResourceKind, ResourcePhase, SchemaIr};
use std::io;
#[cfg(test)]
use tracing::subscriber;

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("capture terminal events")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ResetRssInjection;

impl Drop for ResetRssInjection {
    fn drop(&mut self) {
        meter_trace::inject_rss_unavailable(None);
    }
}

fn generate(
    budget: GenerationBudget,
) -> Result<crate::GeneratedArtifact, crate::GeneratedArtifactFailure> {
    let schema: SchemaIr = serde_json::from_str(r#"{"modules":[{"name":"terminal_resources","is_package":false,"functions":[{"name":"terminal_resources.answer","kind":"Function","return_type":"int"}]}]}"#)
        .expect("parse terminal resource schema");
    Codegen::default()
        .with_budget(budget)
        .modules_from_ir(schema)
        .expect("register terminal resource schema")
        .generate_artifact_with_report_detailed()
}

#[test]
fn resource_failure_events_keep_the_public_error_kind_and_operation_identity() {
    let budget = GenerationBudget {
        max_peak_rss_delta_bytes: Some(u64::MAX),
        ..GenerationBudget::default()
    };
    let (baseline, checkpoints) = meter_trace::capture(|| generate(budget));
    let baseline = baseline.expect("baseline must generate before injecting an OS failure");
    assert!(baseline.artifact.as_ref().contains("pub fn answer"));
    let rss_checkpoints = checkpoints
        .iter()
        .filter(|event| event.starts_with("budget.rss "))
        .count();
    assert!(rss_checkpoints > 0);
    assert_eq!(
        checkpoints
            .iter()
            .rev()
            .find(|event| event.starts_with("budget.rss "))
            .map(String::as_str),
        Some("budget.rss Emission")
    );

    for (code, unavailable) in [
        ("resource_limit_exceeded", false),
        ("resource_measurement_unavailable", true),
    ] {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = Captured(bytes.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .without_time()
            .with_target(false)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _reset = ResetRssInjection;
        let budget = if unavailable {
            // Choose the last bounded RSS checkpoint observed in a successful
            // public call, so the OS failure occurs after emission and identity.
            meter_trace::inject_rss_unavailable(Some(rss_checkpoints));
            budget
        } else {
            GenerationBudget {
                max_output_bytes: 1,
                ..budget
            }
        };
        let failure = subscriber::with_default(subscriber, || generate(budget))
            .expect_err("terminal resource failure must be returned to the caller");
        if unavailable {
            assert!(
                matches!(failure.error(), PyBindgenError::ResourceMeasurementUnavailable(detail)
                if detail.kind == ResourceKind::PeakRssDeltaBytes && detail.phase == ResourcePhase::Emission)
            );
        } else {
            assert!(
                matches!(failure.error(), PyBindgenError::ResourceLimitExceeded(detail)
                if detail.kind == ResourceKind::OutputBytes && detail.phase == ResourcePhase::Emission)
            );
        }
        let log = String::from_utf8(bytes.lock().expect("read terminal events").clone())
            .expect("UTF-8 terminal events");
        assert_eq!(log.matches("generation failed").count(), 1, "{log}");
        assert_eq!(log.matches("generation completed").count(), 0, "{log}");
        assert!(log.contains(&format!("failure_kind=\"{code}\"")), "{log}");
        let operation_id = failure
            .report()
            .operation_id
            .as_deref()
            .expect("failed emission retains operation identity");
        assert!(operation_id.starts_with("op:fnv1a64:"));
        assert!(log.contains(operation_id), "{log}");
    }
}
