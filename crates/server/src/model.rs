use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const ENDPOINT_FILE: &str = "control.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    Checking,
    Offline,
    Recording,
    WaitingContinuation,
    Retrying,
    Failed,
    Stopped,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Checking => "checking",
            Phase::Offline => "offline",
            Phase::Recording => "recording",
            Phase::WaitingContinuation => "continuing",
            Phase::Retrying => "retrying",
            Phase::Failed => "failed",
            Phase::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MonitorView {
    pub monitor: String,
    pub platform: String,
    pub username: String,
    pub phase: Phase,
    pub detail: Option<String>,
    pub error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub next_check_at: Option<DateTime<Utc>>,
    pub last_recorded_at: Option<DateTime<Utc>>,
    pub post_processing: bool,
}

impl MonitorView {
    pub fn new(platform: impl Into<String>, username: impl Into<String>) -> Self {
        let platform = platform.into();
        let username = username.into();
        Self {
            monitor: format!("{platform}:{username}"),
            platform,
            username,
            phase: Phase::Starting,
            detail: None,
            error: None,
            last_checked_at: None,
            next_check_at: None,
            last_recorded_at: None,
            post_processing: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    App,
    Monitor,
    Live,
    Recording,
    Continuation,
    PostProcess,
    Config,
    Error,
}

impl EventKind {
    pub fn label(self) -> &'static str {
        match self {
            EventKind::App => "app",
            EventKind::Monitor => "monitor",
            EventKind::Live => "live",
            EventKind::Recording => "recording",
            EventKind::Continuation => "continuation",
            EventKind::PostProcess => "postprocess",
            EventKind::Config => "config",
            EventKind::Error => "error",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub path: String,
    pub settings: Vec<ConfigSetting>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSetting {
    pub key: String,
    pub category: String,
    pub description: String,
    pub value: String,
    pub default: String,
    pub is_list: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    pub at: DateTime<Utc>,
    pub monitor: Option<String>,
    pub kind: EventKind,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub started_at: DateTime<Utc>,
    pub monitors: Vec<MonitorView>,
    pub events: Vec<Event>,
    pub config_error: Option<String>,
    pub config: ConfigSnapshot,
    pub platforms: Vec<PlatformInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    Monitor { monitor: MonitorView },
    MonitorRemoved { monitor: String },
    Event { event: Event },
    ConfigError { message: Option<String> },
    Config { config: ConfigSnapshot },
    Platforms { platforms: Vec<PlatformInfo> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Snapshot { snapshot: Snapshot },
    Update { update: Update },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

impl Endpoint {
    pub fn validate(&self) -> bool {
        !self.token.is_empty() && self.port != 0
    }
}
