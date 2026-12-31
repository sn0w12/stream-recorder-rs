use crate::model::{ApiError, ConfigSnapshot, Endpoint, EventKind, PlatformInfo, ServerEvent};
use crate::reporter::Reporter;
use axum::Json;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::StreamExt;
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_stream::wrappers::BroadcastStream;

pub trait ConfigBackend: Send + Sync {
    fn snapshot(&self) -> ConfigSnapshot;
    fn set(&self, key: &str, value: &str) -> Result<ConfigSnapshot, String>;
    fn reset(&self, key: &str) -> Result<ConfigSnapshot, String>;
    fn platforms(&self) -> Vec<PlatformInfo> {
        Vec::new()
    }
}

pub struct ServerGuard {
    endpoint_path: PathBuf,
    token: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.task.abort();
        let Ok(content) = std::fs::read_to_string(&self.endpoint_path) else {
            return;
        };
        if let Ok(endpoint) = serde_json::from_str::<Endpoint>(&content)
            && endpoint.token == self.token
        {
            let _ = std::fs::remove_file(&self.endpoint_path);
        }
    }
}

#[derive(Clone)]
struct AppState {
    token: String,
    reporter: Reporter,
    config: Arc<dyn ConfigBackend>,
}

pub async fn serve(
    reporter: Reporter,
    endpoint_path: PathBuf,
    config: Arc<dyn ConfigBackend>,
) -> std::io::Result<ServerGuard> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    write_endpoint(
        &endpoint_path,
        &Endpoint {
            port,
            token: token.clone(),
            pid: std::process::id(),
        },
    )?;

    reporter.set_platforms(config.platforms());
    let state = AppState {
        token: token.clone(),
        reporter,
        config,
    };
    let app = Router::new()
        .route("/snapshot", get(snapshot_handler))
        .route("/events", get(events_handler))
        .route("/config", get(config_handler))
        .route("/config/set", post(set_config_handler))
        .route("/config/reset", post(reset_config_handler))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state);

    let task = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            eprintln!("Control server error: {}", error);
        }
    });

    Ok(ServerGuard {
        endpoint_path,
        token,
        task,
    })
}

fn write_endpoint(path: &Path, endpoint: &Endpoint) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = serde_json::to_vec(endpoint).map_err(std::io::Error::other)?;
    std::fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

async fn require_auth(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if token.is_some_and(|token| token == state.token) {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn snapshot_handler(State(state): State<AppState>) -> Json<crate::Snapshot> {
    Json(state.reporter.snapshot())
}

async fn config_handler(State(state): State<AppState>) -> Json<ConfigSnapshot> {
    Json(state.reporter.snapshot().config)
}

#[derive(Deserialize)]
struct SetConfigRequest {
    key: String,
    value: String,
}

#[derive(Deserialize)]
struct ResetConfigRequest {
    key: String,
}

type ConfigResponse = Result<Json<ConfigSnapshot>, (StatusCode, Json<ApiError>)>;

fn rejected(message: String) -> (StatusCode, Json<ApiError>) {
    (StatusCode::BAD_REQUEST, Json(ApiError { error: message }))
}

async fn set_config_handler(
    State(state): State<AppState>,
    Json(request): Json<SetConfigRequest>,
) -> ConfigResponse {
    match state.config.set(&request.key, &request.value) {
        Ok(snapshot) => {
            state.reporter.set_config(snapshot.clone());
            state.reporter.event(
                EventKind::Config,
                None,
                format!("Updated setting {}", request.key),
            );
            Ok(Json(snapshot))
        }
        Err(error) => Err(rejected(error)),
    }
}

async fn reset_config_handler(
    State(state): State<AppState>,
    Json(request): Json<ResetConfigRequest>,
) -> ConfigResponse {
    match state.config.reset(&request.key) {
        Ok(snapshot) => {
            state.reporter.set_config(snapshot.clone());
            state.reporter.event(
                EventKind::Config,
                None,
                format!("Reset setting {} to default", request.key),
            );
            Ok(Json(snapshot))
        }
        Err(error) => Err(rejected(error)),
    }
}

fn sse_event(payload: ServerEvent) -> Event {
    Event::default()
        .json_data(payload)
        .unwrap_or_else(|_| Event::default().comment("serialization failed"))
}

async fn events_handler(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let reporter = state.reporter;
    let initial = ServerEvent::Snapshot {
        snapshot: reporter.snapshot(),
    };
    let receiver = reporter.subscribe();
    let first = stream::once(async move { Ok(sse_event(initial)) });
    let rest = BroadcastStream::new(receiver).then(move |item| {
        let reporter = reporter.clone();
        async move {
            let payload = match item {
                Ok(update) => ServerEvent::Update { update },
                Err(_) => ServerEvent::Snapshot {
                    snapshot: reporter.snapshot(),
                },
            };
            Ok(sse_event(payload))
        }
    });
    Sse::new(first.chain(rest)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}
