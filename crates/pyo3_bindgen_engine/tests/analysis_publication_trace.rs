//! Publication event coverage in its own binary, independent of other subscribers.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::{Codegen, PublicationPlan, PublicationPolicy};
use std::time::SystemTime;
use std::{env, fs, io, process, time};
use tracing::subscriber;

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn analysis_events_keep_correlation_and_count_the_complete_lock_and_target_sets() {
    let directory = env::temp_dir().join(format!(
        "pyo3_bindgen_analysis_trace_{}_{}",
        process::id(),
        SystemTime::now()
            .duration_since(time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    let input = directory.join("input.json");
    let rust = directory.join("bindings.rs");
    let analysis = directory.join("analysis.json");
    let report = directory.join("report.json");
    fs::write(&input, "{}").unwrap();
    let output = Codegen::default()
        .modules_from_ir(
            serde_json::from_str(r#"{"modules":[{"name":"delivery_trace","is_package":false}]}"#)
                .unwrap(),
        )
        .unwrap()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = Captured(bytes.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .without_time()
        .with_target(false)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    subscriber::with_default(subscriber, || {
        let mut session = PublicationPlan::snapshot_with_analysis(
            PublicationPolicy::cli(),
            Some(&input),
            Some(&rust),
            Some(&report),
            &analysis,
        )
        .unwrap()
        .acquire()
        .unwrap();
        session.set_operation_id(Some(output.analyzed().analysis().operation_id()));
        let _ = session.publish_output(&output.analyzed().generated().artifact);
        let attempt = session.publish_analysis(output.sidecar());
        assert!(matches!(
            attempt.delivery(),
            pyo3_bindgen_engine::AnalysisDeliveryState::Published(_)
        ));
    });
    let log = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    let locks = log
        .lines()
        .find(|line| line.contains("artifact lock set acquired"))
        .unwrap();
    assert!(locks.contains("requested_targets=3"), "{log}");
    let validations: Vec<_> = log
        .lines()
        .filter(|line| line.contains("artifact targets revalidated"))
        .collect();
    assert_eq!(validations.len(), 2, "{log}");
    assert!(
        validations
            .iter()
            .all(|line| line.contains("target_count=4")),
        "{log}"
    );
    let completion = log
        .lines()
        .find(|line| line.contains("analysis publication completed"))
        .unwrap();
    assert!(
        completion.contains(output.analyzed().analysis().operation_id()),
        "{log}"
    );
    assert!(completion.contains("target_kind=\"analysis\""), "{log}");
    assert!(
        completion.contains(&format!("bytes={}", output.sidecar().len())),
        "{log}"
    );
    assert!(completion.contains(&output.sidecar().hash()), "{log}");
    assert!(
        !completion.contains(&directory.display().to_string()),
        "{log}"
    );
    fs::remove_dir_all(directory).unwrap();
}
