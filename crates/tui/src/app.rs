use chrono::{DateTime, Local, Utc};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use server::{Event, MonitorView, Snapshot, Update};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Status,
    History,
}

pub enum Connection {
    Connected,
    Waiting(String),
}

pub struct App {
    pub page: Page,
    pub monitors: Vec<MonitorView>,
    pub events: Vec<Event>,
    pub started_at: Option<DateTime<Utc>>,
    pub config_error: Option<String>,
    pub connection: Connection,
    pub status_selected: usize,
    pub history_selected: usize,
    pub last_event_id: u64,
    pub should_quit: bool,
    pub now: DateTime<Utc>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            page: Page::Status,
            monitors: Vec::new(),
            events: Vec::new(),
            started_at: None,
            config_error: None,
            connection: Connection::Waiting("connecting".to_string()),
            status_selected: 0,
            history_selected: 0,
            last_event_id: 0,
            should_quit: false,
            now: Utc::now(),
        }
    }

    pub fn apply_snapshot(&mut self, snapshot: Snapshot) {
        self.monitors = snapshot.monitors;
        self.monitors.sort_by(|a, b| a.monitor.cmp(&b.monitor));
        self.events = snapshot.events;
        self.events.sort_by_key(|event| event.id);
        self.started_at = Some(snapshot.started_at);
        self.config_error = snapshot.config_error;
        self.last_event_id = self.events.last().map(|event| event.id).unwrap_or(0);
        self.clamp_selection();
    }

    pub fn apply_update(&mut self, update: Update) {
        match update {
            Update::Monitor { monitor } => {
                match self
                    .monitors
                    .iter_mut()
                    .find(|existing| existing.monitor == monitor.monitor)
                {
                    Some(existing) => *existing = monitor,
                    None => {
                        self.monitors.push(monitor);
                        self.monitors.sort_by(|a, b| a.monitor.cmp(&b.monitor));
                    }
                }
            }
            Update::MonitorRemoved { monitor } => {
                self.monitors.retain(|existing| existing.monitor != monitor);
            }
            Update::Event { event } => {
                if event.id > self.last_event_id {
                    self.last_event_id = event.id;
                    self.events.push(event);
                    if self.events.len() > 500 {
                        self.events.remove(0);
                    }
                    if self.history_selected > 0 {
                        self.history_selected += 1;
                    }
                }
            }
            Update::ConfigError { message } => {
                self.config_error = message;
            }
        }
        self.clamp_selection();
    }

    pub fn set_connected(&mut self) {
        self.connection = Connection::Connected;
    }

    pub fn set_waiting(&mut self, message: String) {
        self.connection = Connection::Waiting(message);
    }

    pub fn on_tick(&mut self) {
        self.now = Utc::now();
    }

    fn clamp_selection(&mut self) {
        if self.monitors.is_empty() {
            self.status_selected = 0;
        } else {
            self.status_selected = self.status_selected.min(self.monitors.len() - 1);
        }
        if self.events.is_empty() {
            self.history_selected = 0;
        } else {
            self.history_selected = self.history_selected.min(self.events.len() - 1);
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    self.should_quit = true;
                    return;
                }
                KeyCode::Char('d') => {
                    self.should_quit = true;
                    return;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Tab | KeyCode::BackTab => self.toggle_page(),
            KeyCode::Char('1') => self.page = Page::Status,
            KeyCode::Char('2') => self.page = Page::History,
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::Home | KeyCode::Char('g') => self.set_selection(0),
            KeyCode::End | KeyCode::Char('G') => self.set_selection(usize::MAX),
            _ => {}
        }
    }

    pub fn scroll(&mut self, direction: isize) {
        let step = match self.page {
            Page::Status => 1,
            Page::History => 3,
        };
        self.move_selection(direction * step);
    }

    pub fn select(&mut self, page: Page, index: usize) {
        self.page = page;
        match page {
            Page::Status => self.status_selected = index,
            Page::History => self.history_selected = index,
        }
        self.clamp_selection();
    }

    pub fn toggle_page(&mut self) {
        self.page = match self.page {
            Page::Status => Page::History,
            Page::History => Page::Status,
        };
    }

    fn move_selection(&mut self, delta: isize) {
        let len = match self.page {
            Page::Status => self.monitors.len(),
            Page::History => self.events.len(),
        };
        if len == 0 {
            return;
        }
        let current = match self.page {
            Page::Status => self.status_selected,
            Page::History => self.history_selected,
        };
        let next = (current as isize + delta).clamp(0, len as isize - 1) as usize;
        self.set_selection(next);
    }

    fn set_selection(&mut self, index: usize) {
        match self.page {
            Page::Status => {
                self.status_selected = if self.monitors.is_empty() {
                    0
                } else {
                    index.min(self.monitors.len() - 1)
                };
            }
            Page::History => {
                self.history_selected = if self.events.is_empty() {
                    0
                } else {
                    index.min(self.events.len() - 1)
                };
            }
        }
    }

    pub fn uptime(&self) -> String {
        let Some(started_at) = self.started_at else {
            return "unknown".to_string();
        };
        let seconds = (self.now - started_at).num_seconds().max(0);
        if seconds < 60 {
            format!("{}s", seconds)
        } else if seconds < 3600 {
            format!("{}m", seconds / 60)
        } else if seconds < 86400 {
            format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
        } else {
            format!("{}d {}h", seconds / 86400, (seconds % 86400) / 3600)
        }
    }
}

pub fn relative_past(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - at).num_seconds();
    if seconds < 1 {
        "just now".to_string()
    } else if seconds < 60 {
        format!("{}s ago", seconds)
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else if seconds < 86400 {
        format!("{}h ago", seconds / 3600)
    } else {
        format!("{}d ago", seconds / 86400)
    }
}

pub fn relative_future(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (at - now).num_seconds();
    if seconds <= 0 {
        "now".to_string()
    } else if seconds < 60 {
        format!("in {}s", seconds)
    } else if seconds < 3600 {
        format!("in {}m", seconds / 60)
    } else if seconds < 86400 {
        format!("in {}h", seconds / 3600)
    } else {
        format!("in {}d", seconds / 86400)
    }
}

pub fn clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M:%S").to_string()
}
