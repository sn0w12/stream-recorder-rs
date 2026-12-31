use chrono::{DateTime, Local, Utc};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use server::{ConfigSetting, ConfigSnapshot, Event, MonitorView, PlatformInfo, Snapshot, Update};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Status,
    History,
    Config,
}

pub enum Connection {
    Connected,
    Waiting(String),
}

pub enum Action {
    SetConfig { key: String, value: String },
    ResetConfig { key: String },
}

pub enum InputOutcome {
    None,
    Submit,
    Cancel,
}

pub struct TextInput {
    pub buffer: Vec<char>,
    pub cursor: usize,
}

impl TextInput {
    pub fn new(value: &str) -> Self {
        let buffer: Vec<char> = value.chars().collect();
        let cursor = buffer.len();
        Self { buffer, cursor }
    }

    pub fn text(&self) -> String {
        self.buffer.iter().collect()
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> InputOutcome {
        match key.code {
            KeyCode::Esc => return InputOutcome::Cancel,
            KeyCode::Enter => return InputOutcome::Submit,
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.buffer.remove(self.cursor);
                }
            }
            KeyCode::Delete => {
                if self.cursor < self.buffer.len() {
                    self.buffer.remove(self.cursor);
                }
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.buffer.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.buffer.len(),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.buffer.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.buffer.insert(self.cursor, character);
                self.cursor += 1;
            }
            _ => {}
        }
        InputOutcome::None
    }
}

pub struct EditState {
    pub key: String,
    pub input: TextInput,
}

impl EditState {
    fn new(key: String, value: String) -> Self {
        let value = if value.eq_ignore_ascii_case("none") {
            String::new()
        } else {
            value
        };
        Self {
            key,
            input: TextInput::new(&value),
        }
    }
}

pub enum AddFlow {
    PickPlatform { selected: usize },
    Username { platform: String, input: TextInput },
    FreeForm(TextInput),
}

pub struct MonitorEditor {
    pub entries: Vec<String>,
    pub platforms: Vec<PlatformInfo>,
    pub selected: usize,
    pub adding: Option<AddFlow>,
    pub error: Option<String>,
}

pub fn parse_monitors(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    trimmed
        .split(',')
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

fn advance_add_flow(editor: &mut MonitorEditor, flow: AddFlow, key: &KeyEvent) -> Option<AddFlow> {
    match flow {
        AddFlow::PickPlatform { selected } => match key.code {
            KeyCode::Esc => {
                editor.error = None;
                None
            }
            KeyCode::Up | KeyCode::Char('k') => Some(AddFlow::PickPlatform {
                selected: selected.saturating_sub(1),
            }),
            KeyCode::Down | KeyCode::Char('j') => {
                let next = if editor.platforms.is_empty() {
                    selected
                } else {
                    (selected + 1).min(editor.platforms.len() - 1)
                };
                Some(AddFlow::PickPlatform { selected: next })
            }
            KeyCode::Home | KeyCode::Char('g') => Some(AddFlow::PickPlatform { selected: 0 }),
            KeyCode::End | KeyCode::Char('G') => Some(AddFlow::PickPlatform {
                selected: editor.platforms.len().saturating_sub(1),
            }),
            KeyCode::Enter => {
                if let Some(platform) = editor.platforms.get(selected) {
                    editor.error = None;
                    Some(AddFlow::Username {
                        platform: platform.id.clone(),
                        input: TextInput::new(""),
                    })
                } else {
                    Some(AddFlow::PickPlatform { selected })
                }
            }
            _ => Some(AddFlow::PickPlatform { selected }),
        },
        AddFlow::Username {
            platform,
            mut input,
        } => match input.handle_key(key) {
            InputOutcome::Cancel => {
                editor.error = None;
                None
            }
            InputOutcome::Submit => {
                let username = input.text().trim().to_string();
                if username.is_empty() {
                    editor.error = Some("username cannot be empty".to_string());
                    return Some(AddFlow::Username { platform, input });
                }
                let value = format!("{}:{}", platform, username);
                if editor.entries.contains(&value) {
                    editor.error = Some(format!("{} is already listed", value));
                    return Some(AddFlow::Username { platform, input });
                }
                editor.entries.push(value);
                editor.selected = editor.entries.len() - 1;
                editor.error = None;
                None
            }
            InputOutcome::None => Some(AddFlow::Username { platform, input }),
        },
        AddFlow::FreeForm(mut input) => match input.handle_key(key) {
            InputOutcome::Cancel => {
                editor.error = None;
                None
            }
            InputOutcome::Submit => {
                let value = input.text().trim().to_string();
                let valid = value.split_once(':').is_some_and(|(platform, username)| {
                    !platform.is_empty() && !username.is_empty()
                });
                if !valid {
                    editor.error = Some("expected platform_id:username".to_string());
                    return Some(AddFlow::FreeForm(input));
                }
                if editor.entries.contains(&value) {
                    editor.error = Some(format!("{} is already listed", value));
                    return Some(AddFlow::FreeForm(input));
                }
                editor.entries.push(value);
                editor.selected = editor.entries.len() - 1;
                editor.error = None;
                None
            }
            InputOutcome::None => Some(AddFlow::FreeForm(input)),
        },
    }
}

pub struct App {
    pub page: Page,
    pub monitors: Vec<MonitorView>,
    pub events: Vec<Event>,
    pub config: ConfigSnapshot,
    pub platforms: Vec<PlatformInfo>,
    pub started_at: Option<DateTime<Utc>>,
    pub config_error: Option<String>,
    pub connection: Connection,
    pub status_selected: usize,
    pub history_selected: usize,
    pub config_selected: usize,
    pub editing: Option<EditState>,
    pub monitor_editor: Option<MonitorEditor>,
    pub edit_error: Option<String>,
    pub config_notice: Option<String>,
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
            config: ConfigSnapshot::default(),
            platforms: Vec::new(),
            started_at: None,
            config_error: None,
            connection: Connection::Waiting("connecting".to_string()),
            status_selected: 0,
            history_selected: 0,
            config_selected: 0,
            editing: None,
            monitor_editor: None,
            edit_error: None,
            config_notice: None,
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
        self.config = snapshot.config;
        self.platforms = snapshot.platforms;
        self.platforms.sort_by(|a, b| a.id.cmp(&b.id));
        self.last_event_id = self.events.last().map(|event| event.id).unwrap_or(0);
        self.after_config_change();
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
            Update::Config { config } => {
                self.config = config;
                self.after_config_change();
            }
            Update::Platforms { platforms } => {
                self.platforms = platforms;
                self.platforms.sort_by(|a, b| a.id.cmp(&b.id));
                if let Some(editor) = &mut self.monitor_editor {
                    editor.platforms = self.platforms.clone();
                }
            }
        }
        self.clamp_selection();
    }

    pub fn apply_config(&mut self, config: ConfigSnapshot) {
        self.config = config;
        self.after_config_change();
        self.editing = None;
        self.edit_error = None;
        self.monitor_editor = None;
        self.config_notice = None;
        self.clamp_selection();
    }

    pub fn reject_action(&mut self, message: String) {
        if let Some(editor) = self.monitor_editor.as_mut() {
            editor.error = Some(message);
        } else {
            self.edit_error = Some(message);
        }
    }

    fn after_config_change(&mut self) {
        if let Some(editing) = &self.editing
            && !self
                .config
                .settings
                .iter()
                .any(|setting| setting.key == editing.key)
        {
            self.editing = None;
        }
        if self.monitor_editor.is_some()
            && !self
                .config
                .settings
                .iter()
                .any(|setting| setting.key == "monitors")
        {
            self.monitor_editor = None;
        } else if let Some(editor) = &mut self.monitor_editor
            && editor.selected >= editor.entries.len()
        {
            editor.selected = editor.entries.len().saturating_sub(1);
        }
    }

    pub fn selected_setting(&self) -> Option<&ConfigSetting> {
        self.config.settings.get(self.config_selected)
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
        if self.config.settings.is_empty() {
            self.config_selected = 0;
        } else {
            self.config_selected = self.config_selected.min(self.config.settings.len() - 1);
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Action> {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') | KeyCode::Char('d') => {
                    self.should_quit = true;
                    return None;
                }
                _ => {}
            }
        }
        if self.monitor_editor.is_some() {
            return self.on_monitor_editor_key(key);
        }
        if self.editing.is_some() {
            return self.on_edit_key(key);
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Tab | KeyCode::BackTab => self.toggle_page(),
            KeyCode::Char('1') => self.page = Page::Status,
            KeyCode::Char('2') => self.page = Page::History,
            KeyCode::Char('3') => self.page = Page::Config,
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::Home | KeyCode::Char('g') => self.set_selection(0),
            KeyCode::End | KeyCode::Char('G') => self.set_selection(usize::MAX),
            KeyCode::Enter | KeyCode::Char('e') if self.page == Page::Config => {
                self.start_edit();
            }
            KeyCode::Char('r') if self.page == Page::Config => {
                if let Some(setting) = self.selected_setting() {
                    let key = setting.key.clone();
                    self.config_notice = None;
                    return Some(Action::ResetConfig { key });
                }
            }
            _ => {}
        }
        None
    }

    fn start_edit(&mut self) {
        let Some(setting) = self.selected_setting() else {
            return;
        };
        let key = setting.key.clone();
        let value = setting.value.clone();
        self.config_notice = None;
        self.edit_error = None;
        if key == "monitors" {
            self.monitor_editor = Some(MonitorEditor {
                entries: parse_monitors(&value),
                platforms: self.platforms.clone(),
                selected: 0,
                adding: None,
                error: None,
            });
        } else {
            self.editing = Some(EditState::new(key, value));
        }
    }

    fn on_edit_key(&mut self, key: KeyEvent) -> Option<Action> {
        let editing = self.editing.as_mut()?;
        match editing.input.handle_key(&key) {
            InputOutcome::Submit => {
                let action = Action::SetConfig {
                    key: editing.key.clone(),
                    value: editing.input.text(),
                };
                self.edit_error = None;
                Some(action)
            }
            InputOutcome::Cancel => {
                self.editing = None;
                self.edit_error = None;
                self.config_notice = None;
                None
            }
            InputOutcome::None => {
                self.edit_error = None;
                None
            }
        }
    }

    fn on_monitor_editor_key(&mut self, key: KeyEvent) -> Option<Action> {
        let adding = self
            .monitor_editor
            .as_ref()
            .is_some_and(|editor| editor.adding.is_some());
        if !adding && matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
            self.monitor_editor = None;
            return None;
        }
        let editor = self.monitor_editor.as_mut()?;
        if let Some(flow) = editor.adding.take() {
            editor.adding = advance_add_flow(editor, flow, &key);
            return None;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                editor.selected = editor.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !editor.entries.is_empty() {
                    editor.selected = (editor.selected + 1).min(editor.entries.len() - 1);
                }
            }
            KeyCode::Home | KeyCode::Char('g') => editor.selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                editor.selected = editor.entries.len().saturating_sub(1);
            }
            KeyCode::Char('a') | KeyCode::Insert => {
                editor.error = None;
                editor.adding = Some(if editor.platforms.is_empty() {
                    AddFlow::FreeForm(TextInput::new(""))
                } else {
                    AddFlow::PickPlatform { selected: 0 }
                });
            }
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => {
                if editor.selected < editor.entries.len() {
                    editor.entries.remove(editor.selected);
                    if editor.selected >= editor.entries.len() {
                        editor.selected = editor.entries.len().saturating_sub(1);
                    }
                    editor.error = None;
                }
            }
            KeyCode::Enter | KeyCode::Char('s') => {
                let value = if editor.entries.is_empty() {
                    "none".to_string()
                } else {
                    editor.entries.join(", ")
                };
                return Some(Action::SetConfig {
                    key: "monitors".to_string(),
                    value,
                });
            }
            _ => {}
        }
        None
    }

    pub fn scroll(&mut self, direction: isize) {
        let step = match self.page {
            Page::Status | Page::Config => 1,
            Page::History => 3,
        };
        self.move_selection(direction * step);
    }

    pub fn select(&mut self, page: Page, index: usize) {
        self.page = page;
        match page {
            Page::Status => self.status_selected = index,
            Page::History => self.history_selected = index,
            Page::Config => self.config_selected = index,
        }
        self.clamp_selection();
    }

    pub fn toggle_page(&mut self) {
        self.page = match self.page {
            Page::Status => Page::History,
            Page::History => Page::Config,
            Page::Config => Page::Status,
        };
    }

    fn move_selection(&mut self, delta: isize) {
        let len = match self.page {
            Page::Status => self.monitors.len(),
            Page::History => self.events.len(),
            Page::Config => self.config.settings.len(),
        };
        if len == 0 {
            return;
        }
        let current = match self.page {
            Page::Status => self.status_selected,
            Page::History => self.history_selected,
            Page::Config => self.config_selected,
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
            Page::Config => {
                self.config_selected = if self.config.settings.is_empty() {
                    0
                } else {
                    index.min(self.config.settings.len() - 1)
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
