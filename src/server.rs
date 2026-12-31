use std::{
    collections::VecDeque,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};
use tokio::{
    net::TcpListener,
    sync::watch,
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

use crate::{MAX_TAKE_MS, coverage};

const MAX_APP_BODY: usize = 16 * 1024 * 1024;
const RECENT_REQUESTS: usize = 1024;

type Shared = Arc<Collector>;
type Completion = watch::Receiver<Option<Outcome>>;

struct Collector {
    output_dir: PathBuf,
    poll_timeout: Duration,
    changed: watch::Sender<()>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    pending: Option<Pending>,
    completed: VecDeque<Uuid>,
    closing: bool,
}

struct Pending {
    id: Uuid,
    deadline: Instant,
    destination: PathBuf,
    writing: bool,
    result: watch::Sender<Option<Outcome>>,
}

#[derive(Clone)]
enum Outcome {
    Saved(PathBuf),
    TimedOut,
    InvalidCoverage,
    WriteFailed,
    Closing,
}

impl Outcome {
    fn http_error(self) -> (StatusCode, &'static str) {
        match self {
            Self::Saved(_) => unreachable!("saved snapshots do not have an error"),
            Self::TimedOut => (
                StatusCode::GATEWAY_TIMEOUT,
                "snapshot timed out waiting for the app",
            ),
            Self::InvalidCoverage => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "app did not send valid Istanbul or Canyon coverage",
            ),
            Self::WriteFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save coverage snapshot",
            ),
            Self::Closing => (
                StatusCode::SERVICE_UNAVAILABLE,
                "collector is shutting down",
            ),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TakeRequest {
    #[serde(default = "default_label")]
    pub(crate) label: String,
    #[serde(default = "default_timeout_ms")]
    pub(crate) timeout_ms: u64,
}

fn default_label() -> String {
    "snapshot".into()
}

fn default_timeout_ms() -> u64 {
    30_000
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Saved {
    pub(crate) path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Submission {
    request_id: Option<String>,
    coverage: Option<Box<RawValue>>,
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

impl Collector {
    fn new(output_dir: PathBuf, poll_timeout: Duration) -> Shared {
        Arc::new(Self {
            output_dir,
            poll_timeout,
            changed: watch::channel(()).0,
            inner: Mutex::new(Inner::default()),
        })
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("collector state poisoned")
    }

    fn begin(self: &Arc<Self>, label: &str, timeout_ms: u64) -> Result<Completion, Response> {
        let mut inner = self.guard();
        if inner.closing {
            let (status, message) = Outcome::Closing.http_error();
            return Err(error(status, message));
        }
        if inner.pending.is_some() {
            return Err(error(
                StatusCode::CONFLICT,
                "a snapshot request is already in progress",
            ));
        }
        let id = Uuid::new_v4();
        let label: String = label
            .chars()
            .take(80)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let destination = self.output_dir.join(format!("coverage-{label}-{id}.json"));
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let (result, receiver) = watch::channel(None);
        inner.pending = Some(Pending {
            id,
            deadline,
            destination,
            writing: false,
            result,
        });
        drop(inner);
        self.changed.send_replace(());

        let collector = self.clone();
        let timer_receiver = receiver.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = sleep_until(deadline) => collector.expire(id),
                _ = wait_for_outcome(timer_receiver) => {},
            }
        });
        Ok(receiver)
    }

    fn expire(&self, id: Uuid) {
        let mut inner = self.guard();
        if inner
            .pending
            .as_ref()
            .is_some_and(|p| p.id == id && !p.writing)
        {
            self.finish(&mut inner, Outcome::TimedOut);
        }
    }

    fn finish(&self, inner: &mut Inner, outcome: Outcome) {
        let pending = inner
            .pending
            .take()
            .expect("finish requires a pending request");
        if matches!(outcome, Outcome::Saved(_)) {
            inner.completed.push_back(pending.id);
            if inner.completed.len() > RECENT_REQUESTS {
                inner.completed.pop_front();
            }
        }
        pending.result.send_replace(Some(outcome));
        self.changed.send_replace(());
    }

    fn close(&self) {
        let mut inner = self.guard();
        inner.closing = true;
        if inner.pending.as_ref().is_some_and(|p| !p.writing) {
            self.finish(&mut inner, Outcome::Closing);
        } else {
            self.changed.send_replace(());
        }
    }
}

async fn wait_for_outcome(mut receiver: Completion) -> Outcome {
    receiver
        .wait_for(Option::is_some)
        .await
        .map_or(Outcome::Closing, |outcome| {
            outcome
                .clone()
                .expect("wait condition checks for an outcome")
        })
}

async fn take(State(collector): State<Shared>, Json(request): Json<TakeRequest>) -> Response {
    if !(1..=MAX_TAKE_MS).contains(&request.timeout_ms) {
        return error(
            StatusCode::BAD_REQUEST,
            "timeoutMs must be between 1 and 300000",
        );
    }
    let receiver = match collector.begin(&request.label, request.timeout_ms) {
        Ok(receiver) => receiver,
        Err(response) => return response,
    };
    match wait_for_outcome(receiver).await {
        Outcome::Saved(path) => Json(Saved { path }).into_response(),
        outcome => {
            let (status, message) = outcome.http_error();
            error(status, message)
        }
    }
}

async fn commands(State(collector): State<Shared>) -> Response {
    let mut changed = collector.changed.subscribe();
    timeout(collector.poll_timeout, async {
        loop {
            {
                let inner = collector.guard();
                if inner.closing {
                    return StatusCode::GONE.into_response();
                }
                if let Some(pending) = &inner.pending
                    && Instant::now() < pending.deadline
                {
                    return Json(
                        json!({ "requestId": pending.id.to_string(), "type": "snapshot" }),
                    )
                    .into_response();
                }
            }
            if changed.changed().await.is_err() {
                return StatusCode::GONE.into_response();
            }
        }
    })
    .await
    .unwrap_or_else(|_| StatusCode::NO_CONTENT.into_response())
}

async fn snapshots(State(collector): State<Shared>, body: Bytes) -> Response {
    let Ok(Submission {
        request_id,
        coverage,
    }) = serde_json::from_slice(&body)
    else {
        return error(StatusCode::BAD_REQUEST, "expected a snapshot JSON object");
    };
    let Some(request_id) = request_id.filter(|id| !id.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "missing snapshot request ID");
    };
    let Ok(id) = Uuid::parse_str(&request_id) else {
        return StatusCode::GONE.into_response();
    };

    // Reject unknown IDs before validating the coverage payload.
    {
        let inner = collector.guard();
        if inner.completed.contains(&id) {
            return StatusCode::NO_CONTENT.into_response();
        }
        if !inner.pending.as_ref().is_some_and(|p| p.id == id) {
            return StatusCode::GONE.into_response();
        }
    }
    let coverage = coverage.filter(|raw| coverage::is_coverage(raw));
    let (receiver, write) = {
        let mut inner = collector.guard();
        if inner.completed.contains(&id) {
            return StatusCode::NO_CONTENT.into_response();
        }
        let Some(pending) = inner.pending.as_mut().filter(|p| p.id == id) else {
            return StatusCode::GONE.into_response();
        };
        let receiver = pending.result.subscribe();
        let write = if pending.writing {
            None
        } else if Instant::now() >= pending.deadline {
            collector.finish(&mut inner, Outcome::TimedOut);
            return StatusCode::GONE.into_response();
        } else if let Some(coverage) = coverage {
            pending.writing = true;
            Some((pending.destination.clone(), coverage))
        } else {
            collector.finish(&mut inner, Outcome::InvalidCoverage);
            let (status, message) = Outcome::InvalidCoverage.http_error();
            return error(status, message);
        };
        (receiver, write)
    };
    if let Some((destination, raw)) = write {
        // Once accepted, the write runs to completion even if either HTTP client disconnects.
        let collector = collector.clone();
        tokio::task::spawn_blocking(move || {
            let result = match coverage::save(&destination, &raw) {
                Ok(()) => Outcome::Saved(destination),
                Err(cause) => {
                    eprintln!("covsnap: snapshot write failed: {cause:#}");
                    Outcome::WriteFailed
                }
            };
            collector.finish(&mut collector.guard(), result);
        });
    }
    match wait_for_outcome(receiver).await {
        Outcome::Saved(_) => StatusCode::NO_CONTENT.into_response(),
        outcome => {
            let (status, message) = outcome.http_error();
            error(status, message)
        }
    }
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

async fn local_host(request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    if !host
        .and_then(|h| h.parse::<Authority>().ok())
        .is_some_and(|authority| is_loopback_host(authority.host()))
    {
        return error(
            StatusCode::FORBIDDEN,
            "expected a loopback Host on the control listener",
        );
    }
    next.run(request).await
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

pub(crate) async fn serve(
    device_addr: SocketAddr,
    control_addr: SocketAddr,
    output_dir: PathBuf,
    poll_timeout: Duration,
) -> Result<()> {
    let output_dir =
        std::path::absolute(output_dir).context("could not resolve output directory")?;
    ensure!(
        output_dir.to_str().is_some(),
        "output directory must be a UTF-8 path"
    );
    let device = TcpListener::bind(device_addr)
        .await
        .context("could not bind device listener")?;
    let control = TcpListener::bind(control_addr)
        .await
        .context("could not bind control listener")?;
    let collector = Collector::new(output_dir, poll_timeout);
    let app_routes = Router::new()
        .route("/v1/commands", get(commands))
        .route("/v1/snapshots", post(snapshots))
        .layer(DefaultBodyLimit::max(MAX_APP_BODY))
        .layer(middleware::from_fn(no_store))
        .with_state(collector.clone());
    let control_routes = Router::new()
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route("/v1/take", post(take))
        .layer(DefaultBodyLimit::max(4 * 1024))
        .layer(middleware::from_fn(local_host))
        .layer(middleware::from_fn(no_store))
        .with_state(collector.clone());

    eprintln!(
        "covsnap listening: device=http://{} control=http://{}",
        device.local_addr()?,
        control.local_addr()?
    );
    let (shutdown, rx) = watch::channel(false);
    let servers = async {
        tokio::try_join!(
            axum::serve(device, app_routes).with_graceful_shutdown(shutdown_requested(rx.clone())),
            axum::serve(control, control_routes).with_graceful_shutdown(shutdown_requested(rx)),
        )?;
        Ok::<_, std::io::Error>(())
    };
    tokio::pin!(servers);
    tokio::select! {
        result = &mut servers => result.context("collector listener failed"),
        result = shutdown_signal() => {
            collector.close();
            shutdown.send_replace(true);
            result.context("could not listen for shutdown signals")?;
            servers.await.context("collector shutdown failed")
        }
    }
}

async fn shutdown_requested(mut receiver: watch::Receiver<bool>) {
    let _ = receiver.wait_for(|requested| *requested).await;
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            signal = tokio::signal::ctrl_c() => signal,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}
