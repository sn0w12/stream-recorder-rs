use crate::model::{Endpoint, ServerEvent, Snapshot, Update};
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use std::fmt;
use std::path::Path;

#[derive(Debug)]
pub enum ClientError {
    Unavailable(String),
    Protocol(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Unavailable(message) => write!(f, "{message}"),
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

    let response = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/events", endpoint.port))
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
    let mut client = Client { events };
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
}
