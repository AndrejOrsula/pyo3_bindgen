mod http;
mod limits;
mod sandbox;
mod worker;
mod worker_sandbox;

pub use worker::{run_sandbox_probe_stdio, run_worker_stdio};

/// Failure to establish the sandbox or serve the local HTTP service.
#[derive(Debug)]
pub struct ServeError;

/// Verify Linux enforcement before opening the loopback listener.
pub async fn serve() -> Result<(), ServeError> {
    http::serve().await
}

#[cfg(test)]
mod tests {
    /// Evaluates a `const NAME = a * b * ...;` integer product from the browser client.
    fn browser_limit(name: &str) -> usize {
        let script = include_str!("../site/app.js");
        let prefix = format!("const {name} = ");
        let line = script
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("site/app.js declares {name}"));
        line.strip_suffix(';')
            .expect("browser limits end with a semicolon")
            .split('*')
            .map(|factor| factor.trim().parse::<usize>().expect("integer factor"))
            .product()
    }

    #[test]
    fn browser_limits_match_the_service_limits() {
        assert_eq!(
            browser_limit("MAX_REQUEST_BYTES"),
            super::limits::MAX_REQUEST_BYTES
        );
        assert_eq!(
            browser_limit("MAX_RESPONSE_BYTES"),
            super::worker::MAX_RESPONSE_BYTES
        );
    }
}
