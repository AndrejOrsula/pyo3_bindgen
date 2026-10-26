use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::FmtSpan;

/// The filter used when `RUST_LOG` is unset.
const DEFAULT_FILTER: &str = "pyo3_bindgen_cli=off,pyo3_bindgen_cli::capture_replay=warn,\
pyo3_bindgen_cli::stub_replay=warn,pyo3_bindgen_engine=warn";

fn ansi_enabled(stderr_is_terminal: bool, no_color: bool) -> bool {
    stderr_is_terminal && !no_color
}

/// Install the CLI's structured tracing subscriber.
///
/// `RUST_LOG` controls verbosity. Without it, engine, capture-replay, and static-stub replay
/// warnings remain visible while informational phase and timing events stay quiet. If an
/// embedding application already installed a global subscriber, this function leaves it
/// unchanged.
pub fn init_observability() {
    use std::io::IsTerminal as _;

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_span_events(FmtSpan::CLOSE)
        .with_writer(std::io::stderr)
        .with_ansi(ansi_enabled(
            std::io::stderr().is_terminal(),
            std::env::var_os("NO_COLOR").is_some(),
        ))
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .expect("the capture buffer is not poisoned")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for Captured {
        type Writer = Self;

        fn make_writer(&self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn default_filter_shows_replay_warnings_only() {
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(DEFAULT_FILTER))
            .with_writer(captured.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "pyo3_bindgen_cli::stub_replay", "stub warning shown");
            tracing::info!(target: "pyo3_bindgen_cli::stub_replay", "stub info hidden");
            tracing::warn!(target: "pyo3_bindgen_cli::capture_replay", "capture warning shown");
            tracing::warn!(target: "pyo3_bindgen_cli", "cli warning hidden");
            tracing::warn!(target: "pyo3_bindgen_engine", "engine warning shown");
        });
        let output = String::from_utf8(
            captured
                .0
                .lock()
                .expect("the capture buffer is not poisoned")
                .clone(),
        )
        .expect("tracing output is UTF-8");
        for shown in [
            "stub warning shown",
            "capture warning shown",
            "engine warning shown",
        ] {
            assert!(output.contains(shown), "{shown:?} missing from {output:?}");
        }
        for hidden in ["stub info hidden", "cli warning hidden"] {
            assert!(
                !output.contains(hidden),
                "{hidden:?} leaked into {output:?}"
            );
        }
    }

    #[test]
    fn ansi_requires_a_terminal_and_no_color_absence() {
        assert!(ansi_enabled(true, false));
        assert!(!ansi_enabled(true, true));
        assert!(!ansi_enabled(false, false));
        assert!(!ansi_enabled(false, true));
    }
}
