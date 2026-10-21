//! Isolate the thread-local tracing subscriber from other integration binaries.
#![allow(clippy::unwrap_used)]

use pyo3_bindgen_engine::{Codegen, SchemaIr, analysis::PrecisionPolicy};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn precision_failure_events_are_correlated_and_precede_success_or_warnings() {
    for (policy, code) in [
        (PrecisionPolicy::new(0), "precision_limit_exceeded"),
        (
            PrecisionPolicy::new(0)
                .with_symbols(["private_pattern_SENTINEL"])
                .unwrap(),
            "precision_empty_selection",
        ),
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
        let failure = tracing::subscriber::with_default(subscriber, || {
            let schema: SchemaIr = serde_json::from_str(
                r#"{"modules":[{"name":"precision_trace","is_package":false,
                "functions":[{"name":"precision_trace.f","kind":"Function","return_type":""}]
            }]}"#,
            )
            .unwrap();
            Codegen::default()
                .modules_from_ir(schema)
                .unwrap()
                .generate_artifact_with_precision(policy)
                .unwrap_err()
        });
        assert_eq!(failure.code(), code);
        let log = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert_eq!(
            log.matches("precision policy evaluated").count(),
            1,
            "{log}"
        );
        assert_eq!(log.matches("generation failed").count(), 1, "{log}");
        assert!(log.contains(&format!("failure_kind=\"{code}\"")), "{log}");
        assert!(
            log.contains(failure.report().operation_id.as_deref().unwrap()),
            "{log}"
        );
        assert!(!log.contains("generation completed"), "{log}");
        assert!(!log.contains("private_pattern_SENTINEL"), "{log}");
        assert!(!log.contains("WARN"), "{log}");
    }
}
