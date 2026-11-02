use crate::sandbox::{Backend, BackendError, WorkerOutput};
use crate::{ServeError, worker};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use std::future::Future;
use std::net::IpAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

const LISTEN_ADDRESS: &str = "127.0.0.1:8787";
const MAX_QUEUED: usize = 16;
const ACTIVE_JOBS: usize = 2;
const MAX_DIAGNOSTICS_BYTES: usize = 128 * 1024;
const QUEUE_DEADLINE: Duration = Duration::from_secs(30);
const BODY_READ_DEADLINE: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 64;
const HEADER_READ_DEADLINE: Duration = Duration::from_secs(10);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_secs(1);

type RunFuture<'a> = Pin<Box<dyn Future<Output = Result<WorkerOutput, BackendError>> + Send + 'a>>;

trait JobRunner: Send + Sync + 'static {
    fn run(&self, input: Vec<u8>, cancel: CancellationToken) -> RunFuture<'_>;
}

impl JobRunner for Backend {
    fn run(&self, input: Vec<u8>, cancel: CancellationToken) -> RunFuture<'_> {
        Box::pin(async move { Backend::run(self, input, cancel).await })
    }
}

#[derive(Clone)]
struct AppState {
    backend: Arc<dyn JobRunner>,
    active: Arc<Semaphore>,
    capacity: Arc<Semaphore>,
    shutdown: CancellationToken,
}

impl AppState {
    fn new(backend: Arc<dyn JobRunner>, shutdown: CancellationToken) -> Self {
        Self {
            backend,
            active: Arc::new(Semaphore::new(ACTIVE_JOBS)),
            capacity: Arc::new(Semaphore::new(ACTIVE_JOBS + MAX_QUEUED)),
            shutdown,
        }
    }
}

pub(crate) async fn serve() -> Result<(), ServeError> {
    let worker = std::env::current_exe().map_err(|_| ServeError)?;
    let backend = Arc::new(
        Backend::preflight(Path::new(&worker))
            .await
            .map_err(|_| ServeError)?,
    );
    let listener = TcpListener::bind(LISTEN_ADDRESS)
        .await
        .map_err(|_| ServeError)?;
    serve_listener(listener, backend)
        .await
        .map_err(|_| ServeError)
}

async fn serve_listener(listener: TcpListener, backend: Arc<dyn JobRunner>) -> std::io::Result<()> {
    let shutdown = CancellationToken::new();
    let app = router_with_shutdown(backend, shutdown.clone());
    serve_connections(
        listener,
        app,
        ConnectionLimits::DEFAULT,
        shutdown,
        shutdown_signal(),
    )
    .await
}

struct ConnectionLimits {
    max_connections: usize,
    header_read: Duration,
}

impl ConnectionLimits {
    const DEFAULT: Self = Self {
        max_connections: MAX_CONNECTIONS,
        header_read: HEADER_READ_DEADLINE,
    };
}

async fn serve_connections(
    listener: TcpListener,
    app: Router,
    limits: ConnectionLimits,
    shutdown: CancellationToken,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    // `axum::serve` sets no header deadline and no connection cap, so a client that
    // opens connections and never finishes its headers would hold them forever.
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    let graceful = GracefulShutdown::new();
    tokio::pin!(stop);
    loop {
        let permit = tokio::select! {
            () = &mut stop => break,
            () = shutdown.cancelled() => break,
            permit = Arc::clone(&slots).acquire_owned() => {
                permit.expect("the connection semaphore is never closed")
            }
        };
        let stream = tokio::select! {
            () = &mut stop => break,
            () = shutdown.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(_) => {
                    // Like `axum::serve`: back off on a transient failure such as EMFILE.
                    tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                    continue;
                }
            },
        };
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.header_read)
            .serve_connection(TokioIo::new(stream), TowerToHyperService::new(app.clone()));
        let connection = graceful.watch(connection);
        tokio::spawn(async move {
            // A failed connection concerns only its client.
            let _ = connection.await;
            drop(permit);
        });
    }
    shutdown.cancel();
    graceful.shutdown().await;
    Ok(())
}

#[cfg(test)]
fn router(backend: Arc<dyn JobRunner>) -> Router {
    router_with_state(AppState::new(backend, CancellationToken::new()))
}

fn router_with_shutdown(backend: Arc<dyn JobRunner>, shutdown: CancellationToken) -> Router {
    router_with_state(AppState::new(backend, shutdown))
}

fn router_with_state(state: AppState) -> Router {
    Router::new()
        .route("/", axum::routing::get(index))
        .route("/assets/app.js", axum::routing::get(app_js))
        .route("/assets/style.css", axum::routing::get(style_css))
        .route("/generate", axum::routing::post(generate))
        .with_state(state)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let terminate = async {
            if let Ok(mut signal) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                signal.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn index() -> Response {
    static_asset(
        include_str!("../site/index.html"),
        "text/html; charset=utf-8",
    )
}

async fn app_js() -> Response {
    static_asset(
        include_str!("../site/app.js"),
        "text/javascript; charset=utf-8",
    )
}

async fn style_css() -> Response {
    static_asset(include_str!("../site/style.css"), "text/css; charset=utf-8")
}

fn static_asset(body: &'static str, content_type: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
        ),
    );
    response
}

async fn generate(State(state): State<AppState>, request: Request) -> Response {
    if state.shutdown.is_cancelled() {
        return service_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "backend_unavailable",
            "The isolated generator is shutting down.",
        );
    }
    if !same_origin_or_non_browser(request.headers()) {
        return service_error(
            StatusCode::FORBIDDEN,
            "origin_rejected",
            "Request origin is not allowed.",
        );
    }
    if !is_json_content_type(request.headers()) {
        return service_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_content_type",
            "Content-Type must be application/json.",
        );
    }
    if has_declared_oversize(request.headers(), worker::MAX_REQUEST_BYTES) {
        return service_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "The request exceeds the service limit.",
        );
    }
    // Reserve one of the fixed eighteen admission slots before buffering any body.
    // This bounds aggregate request memory even when clients send slowly or concurrently.
    let queue_slot = match state.capacity.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return service_error(
                StatusCode::TOO_MANY_REQUESTS,
                "queue_full",
                "The generation queue is full.",
            );
        }
    };
    let body = request.into_body();
    let body_result = tokio::select! {
        _ = state.shutdown.cancelled() => {
            return service_error(StatusCode::SERVICE_UNAVAILABLE, "backend_unavailable", "The isolated generator is shutting down.");
        }
        result = tokio::time::timeout(
            BODY_READ_DEADLINE,
            axum::body::to_bytes(body, worker::MAX_REQUEST_BYTES),
        ) => result,
    };
    let input = match body_result {
        Ok(Ok(bytes)) => bytes.to_vec(),
        Ok(Err(_)) => {
            return service_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "The request exceeds the service limit.",
            );
        }
        Err(_) => {
            return service_error(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "The request body did not arrive before the deadline.",
            );
        }
    };

    let active_slot = match tokio::select! {
        _ = state.shutdown.cancelled() => {
            return service_error(StatusCode::SERVICE_UNAVAILABLE, "backend_unavailable", "The isolated generator is shutting down.");
        }
        result = tokio::time::timeout(QUEUE_DEADLINE, state.active.clone().acquire_owned()) => result,
    } {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => {
            return service_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "backend_unavailable",
                "The isolated generator is unavailable.",
            );
        }
        Err(_) => {
            return service_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "queue_timeout",
                "The request waited too long in the generation queue.",
            );
        }
    };
    if state.shutdown.is_cancelled() {
        return service_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "backend_unavailable",
            "The isolated generator is shutting down.",
        );
    }

    let cancellation = state.shutdown.child_token();
    let mut cancel_on_disconnect = CancelOnDrop::new(cancellation.clone());
    let runner = Arc::clone(&state.backend);
    let task_cancel = cancellation.clone();
    let fail_closed = state.shutdown.clone();
    let task = tokio::spawn(async move {
        // Keep both permits until the backend has confirmed complete group cleanup.
        let _queue_slot: OwnedSemaphorePermit = queue_slot;
        let _active_slot: OwnedSemaphorePermit = active_slot;
        // Declared after permits so panic/cancellation latches shutdown before releasing them.
        let mut fatal_guard = FailClosedOnDrop::new(fail_closed);
        let result = runner.run(input, task_cancel).await;
        if !matches!(result, Err(BackendError::CleanupFailed)) {
            fatal_guard.disarm();
        }
        result
    });
    let result = task.await;
    cancel_on_disconnect.disarm();

    match result {
        Ok(Ok(output)) => worker_response(output),
        Ok(Err(error)) => {
            if error == BackendError::CleanupFailed {
                state.shutdown.cancel();
            }
            backend_error(error)
        }
        Err(_) => {
            // A task panic or abort can bypass backend cleanup; fail closed for this server.
            state.shutdown.cancel();
            service_error(
                StatusCode::BAD_GATEWAY,
                "backend_unavailable",
                "The isolated generator failed.",
            )
        }
    }
}

struct CancelOnDrop {
    token: CancellationToken,
    armed: bool,
}

impl CancelOnDrop {
    fn new(token: CancellationToken) -> Self {
        Self { token, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
        }
    }
}

struct FailClosedOnDrop {
    shutdown: CancellationToken,
    armed: bool,
}

impl FailClosedOnDrop {
    fn new(shutdown: CancellationToken) -> Self {
        Self {
            shutdown,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FailClosedOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.shutdown.cancel();
        }
    }
}

fn worker_response(output: WorkerOutput) -> Response {
    if output.stdout.len() > worker::MAX_RESPONSE_BYTES
        || output.stderr.len() > MAX_DIAGNOSTICS_BYTES
    {
        return service_error(
            StatusCode::BAD_GATEWAY,
            "response_too_large",
            "The generated response exceeds the service limit.",
        );
    }
    let document: Value = match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(document) if document.is_object() => document,
        _ => {
            return service_error(
                StatusCode::BAD_GATEWAY,
                "backend_unavailable",
                "The isolated generator returned an invalid response.",
            );
        }
    };
    if document.get("error").is_some() {
        return match serde_json::from_slice::<ErrorEnvelope>(&output.stdout) {
            Ok(envelope) => {
                let (status, code, message) = worker_error(&envelope.error.code);
                service_error(status, code, message)
            }
            Err(_) => service_error(
                StatusCode::BAD_GATEWAY,
                "backend_unavailable",
                "The isolated generator returned an invalid response.",
            ),
        };
    }
    match serde_json::from_slice::<SuccessEnvelope>(&output.stdout) {
        Ok(envelope) => {
            if envelope.rust.len() > worker::MAX_RUST_BYTES
                || envelope.analysis.get().len() > worker::MAX_RESPONSE_BYTES
                || !envelope.analysis.get().trim_start().starts_with('{')
                || !envelope.report.is_object()
            {
                return service_error(
                    StatusCode::BAD_GATEWAY,
                    "backend_unavailable",
                    "The isolated generator returned an invalid response.",
                );
            }
            let mut response = Response::new(Body::from(output.stdout));
            *response.status_mut() = StatusCode::OK;
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(_) => service_error(
            StatusCode::BAD_GATEWAY,
            "backend_unavailable",
            "The isolated generator returned an invalid response.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SuccessEnvelope {
    rust: String,
    analysis: Box<RawValue>,
    report: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorEnvelope {
    error: WorkerError,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerError {
    code: String,
    // Required only so a malformed worker envelope fails closed. Clients receive the fixed
    // public message for `code`; the service has no log sink, and this text is the worker's
    // own fixed message for the same code (`worker::error_response`).
    #[allow(dead_code)]
    message: String,
}

fn worker_error(code: &str) -> (StatusCode, &'static str, &'static str) {
    match code {
        "invalid_request" => (
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The request is not a valid external IR envelope.",
        ),
        "request_too_large" => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "The request exceeds the service limit.",
        ),
        "generation_limit_exceeded" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "generation_limit_exceeded",
            "The IR exceeds a generation resource limit.",
        ),
        "response_too_large" => (
            StatusCode::BAD_GATEWAY,
            "response_too_large",
            "The generated response exceeds the service limit.",
        ),
        "generation_failed" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "generation_failed",
            "The generator could not process this request.",
        ),
        _ => (
            StatusCode::BAD_GATEWAY,
            "backend_unavailable",
            "The isolated generator failed.",
        ),
    }
}

fn backend_error(error: BackendError) -> Response {
    match error {
        BackendError::Unavailable | BackendError::CleanupFailed => service_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "backend_unavailable",
            "The isolated generator is unavailable.",
        ),
        BackendError::InputTooLarge => service_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "The request exceeds the service limit.",
        ),
        BackendError::TimedOut => service_error(
            StatusCode::GATEWAY_TIMEOUT,
            "generation_timeout",
            "The generator exceeded its time limit.",
        ),
        BackendError::Cancelled => service_error(
            StatusCode::from_u16(499).expect("499 is a valid status"),
            "cancelled",
            "The request was cancelled.",
        ),
        BackendError::OutputTooLarge => service_error(
            StatusCode::BAD_GATEWAY,
            "response_too_large",
            "The generated response exceeds the service limit.",
        ),
        BackendError::Failed => service_error(
            StatusCode::BAD_GATEWAY,
            "backend_unavailable",
            "The isolated generator failed.",
        ),
    }
}

fn service_error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    let body = serde_json::json!({ "error": { "code": code, "message": message } });
    let mut response = (status, axum::Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
}

fn has_declared_oversize(headers: &HeaderMap, maximum: usize) -> bool {
    headers
        .get_all(header::CONTENT_LENGTH)
        .iter()
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|value| value > maximum as u64)
}

fn same_origin_or_non_browser(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Ok(uri) = origin
        .to_str()
        .unwrap_or_default()
        .parse::<axum::http::Uri>()
    else {
        return false;
    };
    if uri.scheme_str() != Some("http") || uri.path() != "/" || uri.query().is_some() {
        return false;
    }
    let Some(authority) = uri.authority() else {
        return false;
    };
    if !authority.as_str().eq_ignore_ascii_case(host) {
        return false;
    }
    let host_name = authority.host();
    host_name.eq_ignore_ascii_case("localhost")
        || host_name
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN};
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    use tower::ServiceExt;

    #[derive(Clone, Copy)]
    enum FakeRunnerMode {
        Complete,
        WaitForCancellation,
    }

    struct FakeRunner {
        starts: AtomicUsize,
        cancellations: AtomicUsize,
        cancelled: Notify,
        mode: FakeRunnerMode,
        failure: Option<BackendError>,
    }

    impl FakeRunner {
        fn new(mode: FakeRunnerMode) -> Self {
            Self {
                starts: AtomicUsize::new(0),
                cancellations: AtomicUsize::new(0),
                cancelled: Notify::new(),
                mode,
                failure: None,
            }
        }

        fn failing(error: BackendError) -> Self {
            Self {
                failure: Some(error),
                ..Self::new(FakeRunnerMode::Complete)
            }
        }
    }

    impl JobRunner for FakeRunner {
        fn run(&self, _input: Vec<u8>, cancel: CancellationToken) -> RunFuture<'_> {
            Box::pin(async move {
                self.starts.fetch_add(1, Ordering::SeqCst);
                if let Some(error) = self.failure {
                    return Err(error);
                }
                if matches!(self.mode, FakeRunnerMode::WaitForCancellation) {
                    cancel.cancelled().await;
                    self.cancellations.fetch_add(1, Ordering::SeqCst);
                    self.cancelled.notify_one();
                    return Err(BackendError::Cancelled);
                }
                Ok(WorkerOutput {
                    stdout: worker::process(
                        br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#,
                    ),
                    stderr: Vec::new(),
                })
            })
        }
    }

    struct PanicThenWaitRunner {
        starts: AtomicUsize,
        panic_gate: Notify,
    }

    impl JobRunner for PanicThenWaitRunner {
        fn run(&self, _input: Vec<u8>, cancel: CancellationToken) -> RunFuture<'_> {
            Box::pin(async move {
                match self.starts.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        self.panic_gate.notified().await;
                        panic!("test backend panic before cleanup confirmation");
                    }
                    1 => {
                        cancel.cancelled().await;
                        Err(BackendError::Cancelled)
                    }
                    _ => panic!("fatal shutdown must prevent later backend jobs"),
                }
            })
        }
    }

    fn request(path: &str, body: Vec<u8>) -> Request {
        Request::builder()
            .method("POST")
            .uri(path)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn fixed_routes_serve_the_embedded_ui_and_success_manifest() {
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::Complete));
        let app = router(runner.clone());
        let page = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        assert!(
            String::from_utf8(
                axum::body::to_bytes(page.into_body(), 16 * 1024)
                    .await
                    .unwrap()
                    .to_vec()
            )
            .unwrap()
            .contains("External IR")
        );

        let response = app
            .oneshot(request(
                "/generate",
                br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec(),
            ))
            .await
            .unwrap();
        let response_status = response.status();
        let response_body = axum::body::to_bytes(response.into_body(), worker::MAX_RESPONSE_BYTES)
            .await
            .unwrap();
        assert_eq!(
            response_status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&response_body)
        );
        let value: Value = serde_json::from_slice(&response_body).unwrap();
        assert!(value["rust"].is_string());
        assert!(value["analysis"].is_object());
        assert!(value["report"].is_object());
        assert_eq!(runner.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn body_limit_and_content_type_reject_before_enqueue() {
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::Complete));
        let app = router(runner.clone());
        let too_large = app
            .clone()
            .oneshot(request(
                "/generate",
                vec![b' '; worker::MAX_REQUEST_BYTES + 1],
            ))
            .await
            .unwrap();
        assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let wrong_type = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/generate")
                    .header(CONTENT_TYPE, "text/plain")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong_type.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(runner.starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn dropping_the_http_future_cancels_the_worker_job() {
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::WaitForCancellation));
        let app = router(runner.clone());
        let task = tokio::spawn(app.oneshot(request(
            "/generate",
            br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec(),
        )));
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if runner.starts.load(Ordering::SeqCst) != 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("worker started");
        task.abort();
        tokio::time::timeout(Duration::from_secs(1), runner.cancelled.notified())
            .await
            .expect("worker cancellation token signalled");
    }

    #[tokio::test]
    async fn unconfirmed_cleanup_latches_service_shutdown_before_new_admission() {
        let runner = Arc::new(FakeRunner::failing(BackendError::CleanupFailed));
        let shutdown = CancellationToken::new();
        let app = router_with_shutdown(runner.clone(), shutdown.clone());
        let first = app
            .clone()
            .oneshot(request(
                "/generate",
                br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec(),
            ))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(shutdown.is_cancelled());

        let second = app
            .oneshot(request(
                "/generate",
                br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec(),
            ))
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(runner.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn panic_latches_shutdown_before_releasing_slots_to_waiters() {
        let runner = Arc::new(PanicThenWaitRunner {
            starts: AtomicUsize::new(0),
            panic_gate: Notify::new(),
        });
        let shutdown = CancellationToken::new();
        let state = AppState::new(runner.clone(), shutdown.clone());
        let capacity = state.capacity.clone();
        let app = router_with_state(state);
        let body = br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec();
        let first_app = app.clone();
        let first_body = body.clone();
        let first = tokio::spawn(async move {
            first_app
                .oneshot(request("/generate", first_body))
                .await
                .unwrap()
        });
        wait_until(|| runner.starts.load(Ordering::SeqCst) == 1).await;

        let second_app = app.clone();
        let second_body = body.clone();
        let second = tokio::spawn(async move {
            second_app
                .oneshot(request("/generate", second_body))
                .await
                .unwrap()
        });
        wait_until(|| runner.starts.load(Ordering::SeqCst) == 2).await;

        let waiter_app = app.clone();
        let waiter = tokio::spawn(async move {
            waiter_app
                .oneshot(request("/generate", body))
                .await
                .unwrap()
        });
        wait_until(|| capacity.available_permits() == ACTIVE_JOBS + MAX_QUEUED - 3).await;

        runner.panic_gate.notify_one();
        assert_eq!(first.await.unwrap().status(), StatusCode::BAD_GATEWAY);
        assert_eq!(second.await.unwrap().status().as_u16(), 499);
        assert_eq!(
            waiter.await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(shutdown.is_cancelled());
        assert_eq!(runner.starts.load(Ordering::SeqCst), 2);
        assert_eq!(capacity.available_permits(), ACTIVE_JOBS + MAX_QUEUED);
    }

    async fn wait_until(mut predicate: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !predicate() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("concurrent request state reached");
    }

    #[tokio::test]
    async fn queue_accepts_sixteen_waiters_and_rejects_the_next_request() {
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::WaitForCancellation));
        let state = AppState::new(runner.clone(), CancellationToken::new());
        let queue_capacity = state.capacity.clone();
        let app = router_with_state(state);
        let mut requests = Vec::new();
        for _ in 0..ACTIVE_JOBS + MAX_QUEUED {
            let app = app.clone();
            requests.push(tokio::spawn(async move {
                app.oneshot(request(
                    "/generate",
                    br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec(),
                ))
                .await
            }));
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while queue_capacity.available_permits() != 0
                || runner.starts.load(Ordering::SeqCst) != ACTIVE_JOBS
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("two active and sixteen waiting requests acquired queue slots");

        let overflow = app
            .oneshot(request(
                "/generate",
                br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#.to_vec(),
            ))
            .await
            .unwrap();
        assert_eq!(overflow.status(), StatusCode::TOO_MANY_REQUESTS);
        let value: Value = serde_json::from_slice(
            &axum::body::to_bytes(overflow.into_body(), 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["error"]["code"], "queue_full");

        for request in &requests {
            request.abort();
        }
        for request in requests {
            let _ = request.await;
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while runner.cancellations.load(Ordering::SeqCst) != ACTIVE_JOBS {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("running jobs observed disconnect cancellation");
    }

    #[tokio::test]
    async fn body_readers_are_admitted_before_buffering_and_cancel_on_shutdown() {
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::Complete));
        let shutdown = CancellationToken::new();
        let state = AppState::new(runner.clone(), shutdown.clone());
        let capacity = state.capacity.clone();
        let app = router_with_state(state);
        let mut requests = Vec::new();
        for _ in 0..ACTIVE_JOBS + MAX_QUEUED {
            let app = app.clone();
            requests.push(tokio::spawn(async move {
                let body = Body::from_stream(futures_util::stream::pending::<
                    Result<axum::body::Bytes, Infallible>,
                >());
                app.oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/generate")
                        .header(CONTENT_TYPE, "application/json")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap()
            }));
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while capacity.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("all body readers reserve one of eighteen bounded slots");

        let overflow = app
            .oneshot(request(
                "/generate",
                br#"{"schema":{"modules":[]}}"#.to_vec(),
            ))
            .await
            .unwrap();
        assert_eq!(overflow.status(), StatusCode::TOO_MANY_REQUESTS);

        shutdown.cancel();
        for request in requests {
            let response = request.await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        assert_eq!(capacity.available_permits(), ACTIVE_JOBS + MAX_QUEUED);
        assert_eq!(runner.starts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn browser_origin_requires_same_loopback_authority() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("127.0.0.1:8787"));
        headers.insert(ORIGIN, HeaderValue::from_static("http://127.0.0.1:8787"));
        assert!(same_origin_or_non_browser(&headers));
        headers.insert(
            ORIGIN,
            HeaderValue::from_static("http://127.0.0.1.evil:8787"),
        );
        assert!(!same_origin_or_non_browser(&headers));
        headers.insert(ORIGIN, HeaderValue::from_static("http://localhost:8787"));
        assert!(!same_origin_or_non_browser(&headers));
    }

    #[test]
    fn request_media_and_declared_size_checks_are_explicit() {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("1048577"));
        assert!(is_json_content_type(&headers));
        assert!(has_declared_oversize(&headers, worker::MAX_REQUEST_BYTES));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert!(!is_json_content_type(&headers));
    }

    #[tokio::test]
    async fn worker_error_message_is_validated_but_never_forwarded() {
        let respond = |stdout: &[u8]| {
            worker_response(WorkerOutput {
                stdout: stdout.to_vec(),
                stderr: Vec::new(),
            })
        };

        let response = respond(
            br#"{"error":{"code":"generation_failed","message":"WORKER_PRIVATE_SENTINEL"}}"#,
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("generation_failed"), "{body}");
        assert!(!body.contains("WORKER_PRIVATE_SENTINEL"), "{body}");

        // The message is deserialized only to hold the worker to its protocol shape.
        for malformed in [
            br#"{"error":{"code":"generation_failed"}}"#.as_slice(),
            br#"{"error":{"code":"generation_failed","message":7}}"#.as_slice(),
        ] {
            assert_eq!(respond(malformed).status(), StatusCode::BAD_GATEWAY);
        }
    }

    #[test]
    fn worker_error_codes_have_stable_public_statuses() {
        assert_eq!(worker_error("invalid_request").0, StatusCode::BAD_REQUEST);
        assert_eq!(
            worker_error("generation_limit_exceeded").0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            worker_error("unknown_internal_code").1,
            "backend_unavailable"
        );
    }

    async fn listening(
        limits: ConnectionLimits,
    ) -> (
        std::net::SocketAddr,
        CancellationToken,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::Complete));
        let app = router_with_shutdown(runner, shutdown.clone());
        let server = tokio::spawn(serve_connections(
            listener,
            app,
            limits,
            shutdown.clone(),
            std::future::pending(),
        ));
        (address, shutdown, server)
    }

    async fn get_index(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn stalled_request_headers_close_the_connection_at_the_header_deadline() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (address, shutdown, server) = listening(ConnectionLimits {
            max_connections: 4,
            header_read: Duration::from_millis(200),
        })
        .await;
        let mut stalled = tokio::net::TcpStream::connect(address).await.unwrap();
        stalled
            .write_all(b"GET / HTTP/1.1\r\nHost: loc")
            .await
            .unwrap();

        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), stalled.read_to_end(&mut rest))
            .await
            .expect("the server must close a connection whose headers stall")
            .unwrap();
        assert!(!String::from_utf8_lossy(&rest).contains("200 OK"));

        shutdown.cancel();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn connections_beyond_the_cap_wait_for_a_free_slot() {
        let (address, shutdown, server) = listening(ConnectionLimits {
            max_connections: 1,
            header_read: Duration::from_secs(30),
        })
        .await;
        let holder = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut waiting = tokio::net::TcpStream::connect(address).await.unwrap();
        let response = tokio::spawn(async move { get_index(&mut waiting).await });

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !response.is_finished(),
            "a connection beyond the cap must not be served while the slot is held"
        );
        drop(holder);
        let response = tokio::time::timeout(Duration::from_secs(5), response)
            .await
            .expect("a freed slot must admit the waiting connection")
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");

        shutdown.cancel();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn stopping_cancels_jobs_and_closes_idle_keep_alive_connections() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let runner = Arc::new(FakeRunner::new(FakeRunnerMode::Complete));
        let app = router_with_shutdown(runner, shutdown.clone());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_connections(
            listener,
            app,
            ConnectionLimits::DEFAULT,
            shutdown.clone(),
            async move {
                let _ = stopped.await;
            },
        ));
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        while !String::from_utf8_lossy(&response).contains("200 OK") {
            let mut chunk = [0; 1024];
            let read = client.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0, "the server closed a keep-alive connection early");
            response.extend_from_slice(&chunk[..read]);
        }

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the server must stop")
            .unwrap()
            .unwrap();
        assert!(shutdown.is_cancelled());
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest))
            .await
            .expect("stopping must close idle keep-alive connections")
            .unwrap();
    }
}
