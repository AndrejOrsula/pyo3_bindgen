//! Isolate the thread-local tracing subscriber from other integration binaries.

use std::io::Write;
use std::sync::{Arc, Mutex};

use pyo3_bindgen_engine::analysis::PrecisionPolicy;
use pyo3_bindgen_engine::{Codegen, SchemaIr};
use std::io;
use tracing::subscriber;

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("captured trace buffer lock must not be poisoned")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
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
                .expect("select the private trace sentinel"),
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
        let failure = subscriber::with_default(subscriber, || {
            let schema: SchemaIr = serde_json::from_str(
                r#"{"modules":[{"name":"precision_trace","is_package":false,
                "functions":[{"name":"precision_trace.f","kind":"Function","return_type":""}]
            }]}"#,
            )
            .expect("parse the precision trace schema");
            Codegen::default()
                .modules_from_ir(schema)
                .expect("register the precision trace schema")
                .generate_artifact_with_precision(policy)
                .expect_err("precision policy must reject this trace fixture")
        });
        assert_eq!(failure.code(), code);
        let log_bytes = bytes
            .lock()
            .expect("captured trace buffer lock must not be poisoned")
            .clone();
        let log = String::from_utf8(log_bytes).expect("tracing output must be valid UTF-8");
        assert_eq!(
            log.matches("precision policy evaluated").count(),
            1,
            "{log}"
        );
        assert_eq!(log.matches("generation failed").count(), 1, "{log}");
        assert!(log.contains(&format!("failure_kind=\"{code}\"")), "{log}");
        assert!(
            log.contains(
                failure
                    .report()
                    .operation_id
                    .as_deref()
                    .expect("precision failure report must carry an operation identity")
            ),
            "{log}"
        );
        assert!(!log.contains("generation completed"), "{log}");
        assert!(!log.contains("private_pattern_SENTINEL"), "{log}");
        assert!(!log.contains("WARN"), "{log}");
    }
}
