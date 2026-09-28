//! Capture has its own lifecycle, independent of Rust generation events.

use pyo3_bindgen_engine::{Codegen, Config, capture::CaptureOptions};
use std::{
    collections::BTreeMap,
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
fn capture_lifecycle_reports_only_its_successful_terminal_boundary() {
    for (index, (source, maximum, expected)) in [
        ("", 0, Some("capture_byte_limit_exceeded")),
        ("async def f(): pass", 1_000_000, Some("capture_incomplete")),
        ("", 1_000_000, None),
    ]
    .into_iter()
    .enumerate()
    {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = Captured(bytes.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .without_time()
            .with_target(false)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let result = tracing::subscriber::with_default(subscriber, || {
            Codegen::new(Config::builder().traverse_submodules(false).build())
                .with_capture(
                    CaptureOptions::default()
                        .with_max_bytes(maximum)
                        .with_provenance(BTreeMap::from([(
                            "revision".into(),
                            "private_provenance_SENTINEL".into(),
                        )]))
                        .unwrap(),
                )
                .unwrap()
                .module_from_str(source, &format!("capture_trace_{index}"))
                .unwrap()
                .capture()
        });
        let log = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        match expected {
            Some(code) => {
                assert_eq!(result.unwrap_err().code(), code);
                assert_eq!(log.matches("capture failed").count(), 1, "{log}");
                assert!(log.contains(code), "{log}");
                assert!(!log.contains("capture completed"), "{log}");
            }
            None => {
                let output = result.unwrap();
                assert_eq!(log.matches("capture completed").count(), 1, "{log}");
                assert!(!log.contains("capture failed"), "{log}");
                assert!(log.contains(output.raw_sha256()), "{log}");
                assert!(log.contains(output.manifest().schema_sha256()), "{log}");
            }
        }
        assert!(!log.contains("generation completed"), "{log}");
        assert!(!log.contains("private_provenance_SENTINEL"), "{log}");
        assert!(log.contains("pyo3_bindgen.capture"), "{log}");
    }
}
