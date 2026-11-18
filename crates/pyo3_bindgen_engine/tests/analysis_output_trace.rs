//! Keep serialization event assertions isolated from other tracing integration binaries.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::{Codegen, SchemaIr};
use std::io;
use tracing::subscriber;

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("captured event log mutex must not be poisoned")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn serialization_failure_precedes_success_and_keeps_correlated_bounded_events() {
    for maximum in [0, 1_000_000] {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = Captured(bytes.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .without_time()
            .with_target(false)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let result = subscriber::with_default(subscriber, || {
            let schema: SchemaIr = serde_json::from_str(r#"{"modules":[{"name":"analysis_trace","is_package":false,"functions":[{"name":"analysis_trace.f","kind":"Function","return_type":"private_annotation_SENTINEL"}]}]}"#)
                .expect("analysis trace schema fixture should deserialize");
            Codegen::default()
                .modules_from_ir(schema)
                .expect("analysis trace schema should load")
                .generate_artifact_with_analysis_output(
                    AnalysisOutputOptions::default().with_max_bytes(maximum),
                )
        });
        let log = String::from_utf8(
            bytes
                .lock()
                .expect("captured event log mutex must not be poisoned")
                .clone(),
        )
        .expect("tracing subscriber should capture UTF-8 events");
        if maximum == 0 {
            let failure = result.unwrap_err();
            assert_eq!(failure.code(), "analysis_byte_limit_exceeded");
            assert!(
                log.contains(
                    failure
                        .report()
                        .operation_id
                        .as_deref()
                        .expect("failed analysis operation should have a correlation id")
                ),
                "{log}"
            );
            assert!(
                log.contains("failure_kind=\"analysis_byte_limit_exceeded\""),
                "{log}"
            );
            assert_eq!(log.matches("generation failed").count(), 1, "{log}");
            assert!(!log.contains("generation completed"), "{log}");
            assert!(!log.contains("WARN"), "{log}");
        } else {
            assert!(
                result.is_ok(),
                "generation should succeed with byte limit {maximum}"
            );
            assert_eq!(log.matches("generation completed").count(), 1, "{log}");
            assert!(!log.contains("generation failed"), "{log}");
        }
        assert!(!log.contains("private_annotation_SENTINEL"), "{log}");
    }
}
