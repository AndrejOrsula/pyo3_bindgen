use tracing_subscriber::{fmt::format::FmtSpan, EnvFilter};

/// Install the CLI's structured tracing subscriber.
///
/// `RUST_LOG` controls verbosity. Without it, warnings from the engine remain visible
/// while informational phase and timing events stay quiet. If an embedding application
/// already installed a global subscriber, this function leaves it unchanged.
pub fn init_observability() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("pyo3_bindgen_cli=off,pyo3_bindgen_engine=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_span_events(FmtSpan::CLOSE)
        .with_writer(std::io::stderr)
        .try_init();
}
