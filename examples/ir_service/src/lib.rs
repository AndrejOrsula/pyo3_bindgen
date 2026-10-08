mod http;
mod sandbox;
mod worker;

pub use worker::{run_sandbox_probe_stdio, run_worker_stdio};

#[derive(Debug)]
pub struct ServeError;

/// Verify Linux enforcement before opening the loopback listener.
pub async fn serve() -> Result<(), ServeError> {
    http::serve().await
}
