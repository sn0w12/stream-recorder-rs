use crate::model::{ConfigSnapshot, Event, EventKind, MonitorView, PlatformInfo, Snapshot, Update};
use chrono::Utc;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::broadcast;

const HISTORY_LIMIT: usize = 500;
const BROADCAST_CAPACITY: usize = 512;

struct Inner {
    monitors: BTreeMap<String, MonitorView>,
    events: VecDeque<Event>,
    next_event_id: u64,
    config_error: Option<String>,
    config: ConfigSnapshot,
    platforms: Vec<PlatformInfo>,
    started_at: chrono::DateTime<Utc>,
    sender: broadcast::Sender<Update>,
}

#[derive(Clone)]
pub struct Reporter {
    inner: Arc<Mutex<Inner>>,
}

impl Default for Reporter {
    fn default() -> Self {
        Self::new()
    }
}

impl Reporter {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                monitors: BTreeMap::new(),
                events: VecDeque::new(),
                next_event_id: 1,
                config_error: None,
                config: ConfigSnapshot::default(),
                platforms: Vec::new(),
                started_at: Utc::now(),
                sender,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Update> {
        self.lock().sender.subscribe()
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        Snapshot {
            started_at: inner.started_at,
            monitors: inner.monitors.values().cloned().collect(),
            events: inner.events.iter().cloned().collect(),
            config_error: inner.config_error.clone(),
            config: inner.config.clone(),
            platforms: inner.platforms.clone(),
        }
    }

    pub fn upsert_monitor(&self, view: MonitorView) {
        let mut inner = self.lock();
        inner.monitors.insert(view.monitor.clone(), view.clone());
        let _ = inner.sender.send(Update::Monitor { monitor: view });
    }

    pub fn update_monitor(&self, monitor: &str, update: impl FnOnce(&mut MonitorView)) {
        let mut inner = self.lock();
        let Some(view) = inner.monitors.get_mut(monitor) else {
            return;
        };
        update(view);
        let cloned = view.clone();
        let _ = inner.sender.send(Update::Monitor { monitor: cloned });
    }

    pub fn remove_monitor(&self, monitor: &str) {
        let mut inner = self.lock();
        inner.monitors.remove(monitor);
        let _ = inner.sender.send(Update::MonitorRemoved {
            monitor: monitor.to_string(),
        });
    }

    pub fn event(
        &self,
        kind: EventKind,
        monitor: Option<&str>,
        message: impl Into<String>,
    ) -> Event {
        let mut inner = self.lock();
        let event = Event {
            id: inner.next_event_id,
            at: Utc::now(),
            monitor: monitor.map(str::to_string),
            kind,
            message: message.into(),
        };
        inner.next_event_id += 1;
        inner.events.push_back(event.clone());
        while inner.events.len() > HISTORY_LIMIT {
            inner.events.pop_front();
        }
        let _ = inner.sender.send(Update::Event {
            event: event.clone(),
        });
        event
    }

    pub fn set_config_error(&self, message: Option<String>) {
        let mut inner = self.lock();
        inner.config_error = message.clone();
        let _ = inner.sender.send(Update::ConfigError { message });
    }

    pub fn set_config(&self, config: ConfigSnapshot) {
        let mut inner = self.lock();
        if inner.config == config {
            return;
        }
        inner.config = config.clone();
        let _ = inner.sender.send(Update::Config { config });
    }

    pub fn set_platforms(&self, platforms: Vec<PlatformInfo>) {
        let mut inner = self.lock();
        if inner.platforms == platforms {
            return;
        }
        inner.platforms = platforms.clone();
        let _ = inner.sender.send(Update::Platforms { platforms });
    }
}
