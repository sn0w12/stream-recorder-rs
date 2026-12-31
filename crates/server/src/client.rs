use crate::model::{ApiError, ConfigSnapshot, Endpoint, ServerEvent, Snapshot, Update};
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use serde::Serialize;
use std::fmt;
use std::path::Path;

#[derive(Debug)]
pub enum ClientError {
    Unavailable(String),
    Rejected(String),
    Protocol(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Unavailable(message) => write!(f, "{message}"),
            ClientError::Rejected(message) => write!(f, "{message}"),
            ClientError::Protocol(message) => write!(f, "protocol error: {message}"),
        }
    }
}

impl std::error::Error for ClientError {}

pub enum Incoming {
    Snapshot(Snapshot),
    Update(Update),
}

type EventStream =
    BoxStream<'static, Result<eventsource_stream::Event, EventStreamError<reqwest::Error>>>;

pub struct Client {
    events: EventStream,
    http: reqwest::Client,
    base: String,
    token: String,
}

pub async fn connect(endpoint_path: &Path) -> Result<(Snapshot, Client), ClientError> {
    let content = std::fs::read_to_string(endpoint_path).map_err(|error| {
        ClientError::Unavailable(format!(
            "no running stream-recorder instance ({}: {})",
            endpoint_path.display(),
            error
        ))
    })?;
    let endpoint: Endpoint = serde_json::from_str(&content).map_err(|error| {
        ClientError::Unavailable(format!(
            "invalid endpoint file {}: {}",
            endpoint_path.display(),
            error
        ))
    })?;
    if !endpoint.validate() {
        return Err(ClientError::Unavailable(format!(
            "invalid endpoint file {}",
            endpoint_path.display()
        )));
    }

    let http = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", endpoint.port);
    let response = http
        .get(format!("{}/events", base))
        .bearer_auth(&endpoint.token)
        .send()
        .await
        .map_err(|error| {
            ClientError::Unavailable(format!(
                "cannot reach stream-recorder on port {}: {}",
                endpoint.port, error
            ))
        })?;
    if !response.status().is_success() {
        return Err(ClientError::Unavailable(format!(
            "stream-recorder rejected the connection: {}",
            response.status()
        )));
    }

    let events = response.bytes_stream().eventsource().boxed();
    let mut client = Client {
        events,
        http,
        base,
        token: endpoint.token,
    };
    match client.next().await? {
        Incoming::Snapshot(snapshot) => Ok((snapshot, client)),
        Incoming::Update(_) => Err(ClientError::Protocol(
            "expected snapshot as first event".to_string(),
        )),
    }
}

impl Client {
    pub async fn next(&mut self) -> Result<Incoming, ClientError> {
        loop {
            let event = match self.events.next().await {
                Some(Ok(event)) => event,
                Some(Err(error)) => return Err(ClientError::Protocol(error.to_string())),
                None => {
                    return Err(ClientError::Protocol(
                        "connection closed by server".to_string(),
                    ));
                }
            };
            if event.data.is_empty() {
                continue;
            }
            let payload: ServerEvent = serde_json::from_str(&event.data)
                .map_err(|error| ClientError::Protocol(error.to_string()))?;
            return Ok(match payload {
                ServerEvent::Snapshot { snapshot } => Incoming::Snapshot(snapshot),
                ServerEvent::Update { update } => Incoming::Update(update),
            });
        }
    }

    pub async fn set_config(&self, key: &str, value: &str) -> Result<ConfigSnapshot, ClientError> {
        self.post_config("/config/set", &SetConfigBody { key, value })
            .await
    }

    pub async fn reset_config(&self, key: &str) -> Result<ConfigSnapshot, ClientError> {
        self.post_config("/config/reset", &ResetConfigBody { key })
            .await
    }

    async fn post_config<T: Serialize>(
        &self,
        path: &str,
        body: &T,
    ) -> Result<ConfigSnapshot, ClientError> {
        let response = self
            .http
            .post(format!("{}{}", self.base, path))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .map_err(|error| {
                ClientError::Unavailable(format!("config request failed: {}", error))
            })?;
        let status = response.status();
        if status.is_success() {
            return response
                .json::<ConfigSnapshot>()
                .await
                .map_err(|error| ClientError::Protocol(error.to_string()));
        }
        let text = response.text().await.unwrap_or_default();
        let message = serde_json::from_str::<ApiError>(&text)
            .map(|error| error.error)
            .unwrap_or_else(|_| format!("server returned {}", status));
        Err(ClientError::Rejected(message))
    }
}

#[derive(Serialize)]
struct SetConfigBody<'a> {
    key: &'a str,
    value: &'a str,
}

#[derive(Serialize)]
struct ResetConfigBody<'a> {
    key: &'a str,
}
