use crate::app::{
    AddFlow, App, Connection, Page, clock, parse_monitors, relative_future, relative_past,
};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use server::{ConfigSetting, EventKind, MonitorView, Phase};

mod theme {
    use ratatui::style::Color;

    pub const BG: Color = Color::Rgb(10, 10, 10);
    pub const PANEL: Color = Color::Rgb(17, 17, 17);
    pub const SELECTION: Color = Color::Rgb(30, 30, 30);
    pub const TEXT: Color = Color::Rgb(230, 230, 230);
    pub const MUTED: Color = Color::Rgb(120, 120, 120);
    pub const ACCENT: Color = Color::Rgb(250, 178, 131);
    pub const GREEN: Color = Color::Rgb(127, 216, 143);
    pub const YELLOW: Color = Color::Rgb(229, 192, 123);
    pub const RED: Color = Color::Rgb(224, 108, 117);
    pub const CYAN: Color = Color::Rgb(86, 182, 194);
}

const SIDEBAR_WIDTH: u16 = 26;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Nav(Page),
    Monitor(usize),
    History(usize),
    Config(usize),
}

enum ConfigRow {
    Category(String),
    Setting(usize),
}

fn config_rows(settings: &[ConfigSetting]) -> Vec<ConfigRow> {
    let mut rows = Vec::new();
    let mut current_category: Option<&str> = None;
    for (index, setting) in settings.iter().enumerate() {
        if current_category != Some(setting.category.as_str()) {
            current_category = Some(setting.category.as_str());
            rows.push(ConfigRow::Category(setting.category.clone()));
        }
        rows.push(ConfigRow::Setting(index));
    }
    rows
}

fn config_flat_index(rows: &[ConfigRow], setting_index: usize) -> usize {
    rows.iter()
        .position(|row| matches!(row, ConfigRow::Setting(index) if *index == setting_index))
        .unwrap_or(0)
}

fn config_areas(content: Rect) -> (Rect, Rect) {
    let [table, detail] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(3)]).areas(content);
    (table, detail)
}

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(theme::BG).fg(theme::TEXT)),
        area,
    );
    let (sidebar, main, footer) = body_areas(area);

    render_sidebar(frame, sidebar, app);
    render_main(frame, main, app);
    render_footer(frame, footer, app);
}

fn body_areas(area: Rect) -> (Rect, Rect, Rect) {
    let [body, footer] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let [sidebar, main] =
        Layout::horizontal([Constraint::Length(SIDEBAR_WIDTH), Constraint::Min(1)]).areas(body);
    (sidebar, main, footer)
}

fn sidebar_areas(sidebar: Rect) -> (Rect, Rect, Rect) {
    let [brand, nav, overview] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(4),
        Constraint::Min(0),
    ])
    .areas(sidebar);
    (brand, nav, overview)
}

fn main_areas(main: Rect) -> (Rect, Rect) {
    let area = inset(main, 2, 2, 1, 0);
    if area.width == 0 || area.height == 0 {
        return (Rect::default(), Rect::default());
    }
    let [header, content] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
    (header, content)
}

fn status_table_area(content: Rect, app: &App) -> Rect {
    if app.config_error.is_some() {
        let [_, rest] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(content);
        rest
    } else {
        content
    }
}

fn scroll_offset(total: usize, height: u16, selected: usize) -> usize {
    let height = height as usize;
    if height == 0 || total <= height {
        0
    } else if selected >= height {
        selected + 1 - height
    } else {
        0
    }
}

fn contains(rect: Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

pub fn hit_test(area: Rect, app: &App, column: u16, row: u16) -> Option<Hit> {
    let (sidebar, main, _footer) = body_areas(area);
    if contains(sidebar, column, row) {
        let (_brand, nav, _overview) = sidebar_areas(sidebar);
        if !contains(nav, column, row) || nav.height == 0 {
            return None;
        }
        return match (row - nav.y) as usize {
            0 => Some(Hit::Nav(Page::Status)),
            1 => Some(Hit::Nav(Page::History)),
            2 => Some(Hit::Nav(Page::Config)),
            _ => None,
        };
    }
    if !contains(main, column, row) {
        return None;
    }
    let (_header, content) = main_areas(main);
    if content.width == 0 || content.height == 0 {
        return None;
    }
    match app.page {
        Page::Status => {
            let table_area = status_table_area(content, app);
            if !contains(table_area, column, row) || table_area.height <= 1 {
                return None;
            }
            let rows_top = table_area.y + 1;
            if row < rows_top {
                return None;
            }
            let visible_rows = table_area.height - 1;
            let offset = scroll_offset(app.monitors.len(), visible_rows, app.status_selected);
            let index = (row - rows_top) as usize + offset;
            (index < app.monitors.len()).then_some(Hit::Monitor(index))
        }
        Page::History => {
            if !contains(content, column, row) || content.height <= 1 {
                return None;
            }
            let rows_top = content.y + 1;
            if row < rows_top {
                return None;
            }
            let visible_rows = content.height - 1;
            let offset = scroll_offset(app.events.len(), visible_rows, app.history_selected);
            let index = (row - rows_top) as usize + offset;
            (index < app.events.len()).then_some(Hit::History(index))
        }
        Page::Config => {
            if app.config.settings.is_empty() {
                return None;
            }
            let (table_area, _detail) = config_areas(content);
            if !contains(table_area, column, row) || table_area.height <= 1 {
                return None;
            }
            let rows_top = table_area.y + 1;
            if row < rows_top {
                return None;
            }
            let rows = config_rows(&app.config.settings);
            let selected_row = config_flat_index(&rows, app.config_selected);
            let visible_rows = table_area.height - 1;
            let offset = scroll_offset(rows.len(), visible_rows, selected_row);
            let index = (row - rows_top) as usize + offset;
            match rows.get(index) {
                Some(ConfigRow::Setting(setting)) => Some(Hit::Config(*setting)),
                _ => None,
            }
        }
    }
}

fn inset(area: Rect, left: u16, right: u16, top: u16, bottom: u16) -> Rect {
    let x = area.x.saturating_add(left);
    let y = area.y.saturating_add(top);
    let width = area.width.saturating_sub(left.saturating_add(right));
    let height = area.height.saturating_sub(top.saturating_add(bottom));
    Rect {
        x: x.min(area.x.saturating_add(area.width)),
        y: y.min(area.y.saturating_add(area.height)),
        width,
        height,
    }
}

fn render_sidebar(frame: &mut Frame, area: Rect, app: &App) {
    frame.render_widget(
        Block::default().style(Style::default().bg(theme::PANEL)),
        area,
    );
    let (brand, nav, overview) = sidebar_areas(area);

    let brand_lines = vec![
        Line::from(""),
        Line::from(vec![Span::styled(
            "  stream-recorder",
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )]),
    ];
    frame.render_widget(Paragraph::new(brand_lines), brand);

    let items = vec![
        ListItem::new("  Status"),
        ListItem::new("  History"),
        ListItem::new("  Config"),
    ];
    let list = List::new(items)
        .style(Style::default().fg(theme::MUTED))
        .highlight_style(
            Style::default()
                .bg(theme::SELECTION)
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        );
    let mut state = ListState::default();
    state.select(Some(match app.page {
        Page::Status => 0,
        Page::History => 1,
        Page::Config => 2,
    }));
    frame.render_stateful_widget(list, nav, &mut state);

    let total = app.monitors.len();
    let recording = app
        .monitors
        .iter()
        .filter(|m| m.phase == Phase::Recording || m.post_processing)
        .count();
    let failing = app
        .monitors
        .iter()
        .filter(|m| matches!(m.phase, Phase::Retrying | Phase::Failed))
        .count();
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled("  overview", Style::default().fg(theme::TEXT))),
        Line::from(vec![
            Span::styled("  monitors   ", Style::default().fg(theme::MUTED)),
            Span::styled(total.to_string(), Style::default().fg(theme::TEXT)),
        ]),
        Line::from(vec![
            Span::styled("  recording  ", Style::default().fg(theme::MUTED)),
            Span::styled(
                recording.to_string(),
                Style::default().fg(if recording > 0 {
                    theme::GREEN
                } else {
                    theme::MUTED
                }),
            ),
        ]),
        Line::from(vec![
            Span::styled("  failing    ", Style::default().fg(theme::MUTED)),
            Span::styled(
                failing.to_string(),
                Style::default().fg(if failing > 0 {
                    theme::RED
                } else {
                    theme::MUTED
                }),
            ),
        ]),
        Line::from(vec![
            Span::styled("  events     ", Style::default().fg(theme::MUTED)),
            Span::styled(
                app.events.len().to_string(),
                Style::default().fg(theme::TEXT),
            ),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), overview);
}

fn render_main(frame: &mut Frame, area: Rect, app: &App) {
    let (header, content) = main_areas(area);
    if content.width == 0 || content.height == 0 {
        return;
    }

    match app.page {
        Page::Status => {
            render_header(
                frame,
                header,
                "Status",
                "live state of configured monitors",
                app,
            );
            render_status(frame, content, app);
        }
        Page::History => {
            render_header(frame, header, "History", "event history, newest first", app);
            render_history(frame, content, app);
        }
        Page::Config => {
            let subtitle = if app.config.path.is_empty() {
                "settings"
            } else {
                app.config.path.as_str()
            };
            render_header(frame, header, "Config", subtitle, app);
            render_config(frame, content, app);
        }
    }
    if app.monitor_editor.is_some() {
        render_monitor_popup(frame, frame.area(), app);
    } else if app.editing.is_some() {
        render_edit_popup(frame, frame.area(), app);
    }
}

fn render_header(frame: &mut Frame, area: Rect, title: &str, subtitle: &str, app: &App) {
    let [left, right] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(24)]).areas(area);
    let line = Line::from(vec![
        Span::styled(
            title,
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(subtitle, Style::default().fg(theme::MUTED)),
    ]);
    frame.render_widget(Paragraph::new(line), left);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("uptime {}", app.uptime()),
            Style::default().fg(theme::MUTED),
        )))
        .alignment(Alignment::Right),
        right,
    );
}

fn render_status(frame: &mut Frame, area: Rect, app: &App) {
    let content = status_table_area(area, app);
    if let Some(error) = &app.config_error {
        let [banner, _rest] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("! ", Style::default().fg(theme::RED)),
                Span::styled(
                    format!("config reload failed: {}", error),
                    Style::default().fg(theme::RED),
                ),
            ])),
            banner,
        );
    }

    if app.monitors.is_empty() {
        let lines = match &app.connection {
            Connection::Connected => vec![Line::from(Span::styled(
                "No monitors configured.",
                Style::default().fg(theme::MUTED),
            ))],
            Connection::Waiting(message) => vec![
                Line::from(Span::styled(
                    "Waiting for a running stream-recorder instance...",
                    Style::default().fg(theme::TEXT),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    message.clone(),
                    Style::default().fg(theme::MUTED),
                )),
            ],
        };
        frame.render_widget(Paragraph::new(lines), content);
        return;
    }

    let widths = [
        Constraint::Length(26),
        Constraint::Length(13),
        Constraint::Length(13),
        Constraint::Length(12),
        Constraint::Min(10),
    ];
    let header = Row::new(vec![
        "MONITOR",
        "STATE",
        "LAST CHECK",
        "NEXT CHECK",
        "DETAIL",
    ])
    .style(
        Style::default()
            .fg(theme::MUTED)
            .add_modifier(Modifier::BOLD),
    );
    let rows = app.monitors.iter().map(|monitor| monitor_row(monitor, app));
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .row_highlight_style(Style::default().bg(theme::SELECTION));
    let mut state = TableState::default();
    state.select(Some(app.status_selected));
    frame.render_stateful_widget(table, content, &mut state);
}

fn monitor_row(monitor: &MonitorView, app: &App) -> Row<'static> {
    let state_text = if monitor.post_processing && monitor.phase != Phase::Recording {
        "postprocess".to_string()
    } else {
        monitor.phase.label().to_string()
    };
    let state_style = state_style(monitor);
    let last_check = monitor
        .last_checked_at
        .map(|at| relative_past(at, app.now))
        .unwrap_or_else(|| "never".to_string());
    let next_check = if monitor.phase == Phase::Checking {
        "checking".to_string()
    } else {
        monitor
            .next_check_at
            .map(|at| relative_future(at, app.now))
            .unwrap_or_else(|| "-".to_string())
    };
    let (detail, detail_style) = match &monitor.error {
        Some(error) => (error.clone(), Style::default().fg(theme::RED)),
        None => (
            monitor.detail.clone().unwrap_or_default(),
            Style::default().fg(theme::MUTED),
        ),
    };
    let next_style = if next_check == "now" {
        Style::default().fg(theme::ACCENT)
    } else {
        Style::default().fg(theme::MUTED)
    };

    Row::new(vec![
        Cell::from(monitor.monitor.clone()).style(Style::default().fg(theme::TEXT)),
        Cell::from(state_text).style(state_style),
        Cell::from(last_check).style(Style::default().fg(theme::MUTED)),
        Cell::from(next_check).style(next_style),
        Cell::from(detail).style(detail_style),
    ])
}

fn state_style(monitor: &MonitorView) -> Style {
    let color = match monitor.phase {
        Phase::Recording => theme::GREEN,
        Phase::WaitingContinuation => theme::ACCENT,
        Phase::Checking => theme::CYAN,
        Phase::Retrying => theme::YELLOW,
        Phase::Failed => theme::RED,
        Phase::Offline if monitor.post_processing => theme::CYAN,
        Phase::Offline | Phase::Starting | Phase::Stopped => theme::MUTED,
    };
    let style = Style::default().fg(color);
    if monitor.phase == Phase::Recording {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

fn render_history(frame: &mut Frame, area: Rect, app: &App) {
    if app.events.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No events yet.",
                Style::default().fg(theme::MUTED),
            ))),
            area,
        );
        return;
    }

    let widths = [
        Constraint::Length(8),
        Constraint::Length(26),
        Constraint::Length(13),
        Constraint::Min(10),
    ];
    let header = Row::new(vec!["TIME", "MONITOR", "KIND", "EVENT"]).style(
        Style::default()
            .fg(theme::MUTED)
            .add_modifier(Modifier::BOLD),
    );
    let rows = app.events.iter().rev().map(|event| {
        let monitor = event.monitor.clone().unwrap_or_else(|| "-".to_string());
        let monitor_style = if event.monitor.is_some() {
            Style::default().fg(theme::TEXT)
        } else {
            Style::default().fg(theme::MUTED)
        };
        Row::new(vec![
            Cell::from(clock(event.at)).style(Style::default().fg(theme::MUTED)),
            Cell::from(monitor).style(monitor_style),
            Cell::from(event.kind.label()).style(kind_style(event.kind)),
            Cell::from(event.message.clone()).style(Style::default().fg(theme::TEXT)),
        ])
    });
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .row_highlight_style(Style::default().bg(theme::SELECTION));
    let mut state = TableState::default();
    state.select(Some(app.history_selected));
    frame.render_stateful_widget(table, area, &mut state);
}

fn render_config(frame: &mut Frame, area: Rect, app: &App) {
    if app.config.settings.is_empty() {
        let message = match &app.connection {
            Connection::Connected => "No settings available.".to_string(),
            Connection::Waiting(reason) => format!(
                "Waiting for a running stream-recorder instance...\n\n{}",
                reason
            ),
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::default().fg(theme::MUTED))
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let (table_area, detail_area) = config_areas(area);
    if table_area.width == 0 || table_area.height <= 1 {
        return;
    }
    let rows_model = config_rows(&app.config.settings);
    let rows = rows_model.iter().map(|row| match row {
        ConfigRow::Category(name) => Row::new(vec![
            Cell::from(format!(" {}", name)).style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Cell::from(""),
            Cell::from(""),
        ]),
        ConfigRow::Setting(index) => {
            let setting = &app.config.settings[*index];
            let modified = setting.value != setting.default;
            let editing_text = app
                .editing
                .as_ref()
                .filter(|editing| editing.key == setting.key)
                .map(|editing| editing.input.text());
            let editing = editing_text.is_some();
            let value = if let Some(text) = editing_text {
                text
            } else if setting.key == "monitors" {
                let entries = parse_monitors(&setting.value);
                if entries.is_empty() {
                    "none".to_string()
                } else {
                    format!("{} configured", entries.len())
                }
            } else {
                setting.value.clone()
            };
            Row::new(vec![
                Cell::from(setting.key.clone()).style(Style::default().fg(theme::TEXT)),
                Cell::from(value).style(if modified || editing {
                    Style::default().fg(theme::ACCENT)
                } else {
                    Style::default().fg(theme::TEXT)
                }),
                Cell::from(setting.default.clone()).style(Style::default().fg(theme::MUTED)),
            ])
        }
    });
    let header = Row::new(vec!["SETTING", "VALUE", "DEFAULT"]).style(
        Style::default()
            .fg(theme::MUTED)
            .add_modifier(Modifier::BOLD),
    );
    let widths = [
        Constraint::Length(30),
        Constraint::Min(20),
        Constraint::Length(20),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .row_highlight_style(Style::default().bg(theme::SELECTION));
    let mut state = TableState::default();
    state.select(Some(config_flat_index(&rows_model, app.config_selected)));
    frame.render_stateful_widget(table, table_area, &mut state);

    if let Some(setting) = app.selected_setting() {
        let modified = setting.value != setting.default;
        let mut meta = vec![
            Span::styled("default ", Style::default().fg(theme::MUTED)),
            Span::styled(setting.default.clone(), Style::default().fg(theme::TEXT)),
        ];
        if setting.key == "monitors" {
            meta.push(Span::styled(
                "   monitor editor",
                Style::default().fg(theme::CYAN),
            ));
        } else if setting.is_list {
            meta.push(Span::styled("   list", Style::default().fg(theme::CYAN)));
        }
        if modified {
            meta.push(Span::styled(
                "   modified",
                Style::default().fg(theme::ACCENT),
            ));
        }
        let mut lines = vec![
            Line::from(Span::styled(
                setting.description.clone(),
                Style::default().fg(theme::TEXT),
            )),
            Line::from(meta),
        ];
        if let Some(notice) = &app.config_notice {
            lines.push(Line::from(Span::styled(
                notice.clone(),
                Style::default().fg(theme::RED),
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().bg(theme::BG))
                .wrap(Wrap { trim: true }),
            detail_area,
        );
    }
}

fn render_edit_popup(frame: &mut Frame, area: Rect, app: &App) {
    let Some(editing) = app.editing.as_ref() else {
        return;
    };
    let width = area.width.saturating_sub(8).clamp(40, 84).min(area.width);
    let height = 9.min(area.height);
    if width == 0 || height == 0 {
        return;
    }
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    let popup = Rect::new(x, y, width, height);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::ACCENT))
        .style(Style::default().bg(theme::PANEL));
    let inner = inset(block.inner(popup), 1, 1, 0, 0);
    frame.render_widget(block, popup);
    let [
        title_area,
        desc_area,
        input_area,
        error_area,
        hints_area,
        _rest,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);

    let description = app
        .config
        .settings
        .iter()
        .find(|setting| setting.key == editing.key)
        .map(|setting| setting.description.clone())
        .unwrap_or_default();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("edit ", Style::default().fg(theme::MUTED)),
            Span::styled(
                editing.key.clone(),
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        ])),
        title_area,
    );
    frame.render_widget(
        Paragraph::new(description)
            .style(Style::default().fg(theme::MUTED))
            .wrap(Wrap { trim: true }),
        desc_area,
    );
    let text = editing.input.text();
    let input_line = if text.is_empty() {
        Line::from(vec![
            Span::styled("› ", Style::default().fg(theme::ACCENT)),
            Span::styled("none", Style::default().fg(theme::MUTED)),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", Style::default().fg(theme::ACCENT)),
            Span::styled(text, Style::default().fg(theme::TEXT)),
        ])
    };
    frame.render_widget(Paragraph::new(input_line), input_area);
    let cursor_x = input_area
        .x
        .saturating_add(2)
        .saturating_add(editing.input.cursor as u16)
        .min(
            input_area
                .x
                .saturating_add(input_area.width.saturating_sub(1)),
        );
    frame.set_cursor_position(Position::new(cursor_x, input_area.y));
    if let Some(error) = &app.edit_error {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                error.clone(),
                Style::default().fg(theme::RED),
            ))),
            error_area,
        );
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "enter save  esc cancel  empty clears",
            Style::default().fg(theme::MUTED),
        ))),
        hints_area,
    );
}

fn render_monitor_popup(frame: &mut Frame, area: Rect, app: &App) {
    let Some(editor) = app.monitor_editor.as_ref() else {
        return;
    };
    let width = area.width.saturating_sub(10).clamp(44, 78).min(area.width);
    let height = area.height.saturating_sub(4).clamp(10, 16).min(area.height);
    if width == 0 || height == 0 {
        return;
    }
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    let popup = Rect::new(x, y, width, height);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::ACCENT))
        .style(Style::default().bg(theme::PANEL));
    let inner = inset(block.inner(popup), 1, 1, 0, 0);
    frame.render_widget(block, popup);
    let [title_area, list_area, input_area, error_area, hints_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let subtitle = match &editor.adding {
        Some(AddFlow::PickPlatform { .. }) => "choose a platform".to_string(),
        Some(AddFlow::Username { platform, .. }) => format!("add a {} monitor", platform),
        Some(AddFlow::FreeForm(_)) => "platform_id:username".to_string(),
        None => "platform_id:username entries".to_string(),
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "monitors",
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", subtitle), Style::default().fg(theme::MUTED)),
        ])),
        title_area,
    );

    if let Some(AddFlow::PickPlatform { selected }) = &editor.adding {
        let items: Vec<ListItem> = editor
            .platforms
            .iter()
            .map(|platform| {
                let mut spans = vec![
                    Span::raw("  "),
                    Span::styled(platform.id.clone(), Style::default().fg(theme::ACCENT)),
                ];
                if !platform.name.is_empty() && platform.name != platform.id {
                    spans.push(Span::styled(
                        format!("  {}", platform.name),
                        Style::default().fg(theme::MUTED),
                    ));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        if items.is_empty() {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "No platforms installed.",
                    Style::default().fg(theme::MUTED),
                )),
                list_area,
            );
        } else {
            let list = List::new(items).highlight_style(Style::default().bg(theme::SELECTION));
            let mut state = ListState::default();
            state.select(Some((*selected).min(editor.platforms.len() - 1)));
            frame.render_stateful_widget(list, list_area, &mut state);
        }
    } else if editor.entries.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "No monitors configured. Press a to add one.",
                Style::default().fg(theme::MUTED),
            )),
            list_area,
        );
    } else {
        let items: Vec<ListItem> = editor
            .entries
            .iter()
            .map(|entry| {
                let line = match entry.split_once(':') {
                    Some((platform, username)) => Line::from(vec![
                        Span::raw("  "),
                        Span::styled(platform.to_string(), Style::default().fg(theme::ACCENT)),
                        Span::styled(":", Style::default().fg(theme::MUTED)),
                        Span::styled(username.to_string(), Style::default().fg(theme::TEXT)),
                    ]),
                    None => Line::from(Span::styled(
                        format!("  {}", entry),
                        Style::default().fg(theme::TEXT),
                    )),
                };
                ListItem::new(line)
            })
            .collect();
        let list = List::new(items).highlight_style(Style::default().bg(theme::SELECTION));
        let mut state = ListState::default();
        state.select(Some(editor.selected));
        frame.render_stateful_widget(list, list_area, &mut state);
    }

    match &editor.adding {
        Some(AddFlow::Username { platform, input }) => {
            let text = input.text();
            let value_span = if text.is_empty() {
                Span::styled("username", Style::default().fg(theme::MUTED))
            } else {
                Span::styled(text, Style::default().fg(theme::TEXT))
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("new › ", Style::default().fg(theme::ACCENT)),
                    Span::styled(platform.clone(), Style::default().fg(theme::ACCENT)),
                    Span::styled(":", Style::default().fg(theme::MUTED)),
                    value_span,
                ])),
                input_area,
            );
            let prefix = 6 + platform.chars().count() as u16 + 1;
            let cursor_x = input_area
                .x
                .saturating_add(prefix)
                .saturating_add(input.cursor as u16)
                .min(
                    input_area
                        .x
                        .saturating_add(input_area.width.saturating_sub(1)),
                );
            frame.set_cursor_position(Position::new(cursor_x, input_area.y));
        }
        Some(AddFlow::FreeForm(input)) => {
            let text = input.text();
            let line = if text.is_empty() {
                Line::from(vec![
                    Span::styled("new › ", Style::default().fg(theme::ACCENT)),
                    Span::styled("platform_id:username", Style::default().fg(theme::MUTED)),
                ])
            } else {
                Line::from(vec![
                    Span::styled("new › ", Style::default().fg(theme::ACCENT)),
                    Span::styled(text, Style::default().fg(theme::TEXT)),
                ])
            };
            frame.render_widget(Paragraph::new(line), input_area);
            let cursor_x = input_area
                .x
                .saturating_add(6)
                .saturating_add(input.cursor as u16)
                .min(
                    input_area
                        .x
                        .saturating_add(input_area.width.saturating_sub(1)),
                );
            frame.set_cursor_position(Position::new(cursor_x, input_area.y));
        }
        _ => {}
    }

    if let Some(error) = &editor.error {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                error.clone(),
                Style::default().fg(theme::RED),
            ))),
            error_area,
        );
    }

    let hints = match &editor.adding {
        Some(AddFlow::PickPlatform { .. }) => "j/k choose  enter select  esc cancel",
        Some(AddFlow::Username { .. } | AddFlow::FreeForm(_)) => "enter add  esc cancel",
        None => "a add  d remove  enter save  esc cancel",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            hints,
            Style::default().fg(theme::MUTED),
        ))),
        hints_area,
    );
}

fn kind_style(kind: EventKind) -> Style {
    let color = match kind {
        EventKind::Error => theme::RED,
        EventKind::Live => theme::ACCENT,
        EventKind::Recording => theme::GREEN,
        EventKind::Continuation => theme::YELLOW,
        EventKind::PostProcess | EventKind::Config => theme::CYAN,
        EventKind::App | EventKind::Monitor => theme::MUTED,
    };
    Style::default().fg(color)
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App) {
    frame.render_widget(
        Block::default().style(Style::default().bg(theme::PANEL)),
        area,
    );
    let [left, right] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(24)]).areas(area);
    let hints = match app.page {
        Page::Status => " Tab page  j/k select  q quit",
        Page::History => " Tab page  j/k scroll  g/G ends  q quit",
        Page::Config => " Tab page  enter edit  r reset  q quit",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            hints,
            Style::default().fg(theme::MUTED),
        ))),
        left,
    );
    let (status, color) = match &app.connection {
        Connection::Connected => ("● connected", theme::GREEN),
        Connection::Waiting(_) => ("○ reconnecting", theme::YELLOW),
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("{} ", status),
            Style::default().fg(color),
        )))
        .alignment(Alignment::Right),
        right,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use server::{Event, Snapshot};

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    }

    fn sample_config() -> server::ConfigSnapshot {
        server::ConfigSnapshot {
            path: "config.toml".to_string(),
            settings: vec![
                ConfigSetting {
                    key: "fetch_interval".to_string(),
                    category: "Monitoring".to_string(),
                    description: "How often monitors are fetched".to_string(),
                    value: "2m".to_string(),
                    default: "2m".to_string(),
                    is_list: false,
                },
                ConfigSetting {
                    key: "monitors".to_string(),
                    category: "Monitoring".to_string(),
                    description: "List of platform_id:username to monitor".to_string(),
                    value: "twitch:alice".to_string(),
                    default: "none".to_string(),
                    is_list: true,
                },
                ConfigSetting {
                    key: "max_upload_retries".to_string(),
                    category: "Uploads".to_string(),
                    description: "Maximum number of upload retries".to_string(),
                    value: "3".to_string(),
                    default: "3".to_string(),
                    is_list: false,
                },
            ],
        }
    }

    fn sample_app() -> App {
        let mut app = App::new();
        app.apply_snapshot(Snapshot {
            started_at: chrono::Utc::now(),
            monitors: vec![MonitorView::new("twitch", "alice")],
            events: vec![Event {
                id: 1,
                at: chrono::Utc::now(),
                monitor: Some("twitch:alice".to_string()),
                kind: EventKind::Live,
                message: "Went live".to_string(),
            }],
            config_error: None,
            config: sample_config(),
            platforms: vec![
                server::PlatformInfo {
                    id: "kick".to_string(),
                    name: "Kick".to_string(),
                },
                server::PlatformInfo {
                    id: "twitch".to_string(),
                    name: "Twitch".to_string(),
                },
            ],
        });
        app.set_connected();
        app
    }

    #[test]
    fn renders_status_page() {
        let app = sample_app();
        let screen = screen(&app);
        assert!(screen.contains("Status"));
        assert!(screen.contains("twitch:alice"));
        assert!(screen.contains("starting"));
        assert!(screen.contains("connected"));
    }

    #[test]
    fn renders_history_page() {
        let mut app = sample_app();
        app.page = Page::History;
        let screen = screen(&app);
        assert!(screen.contains("History"));
        assert!(screen.contains("Went live"));
    }

    #[test]
    fn renders_config_page_from_snapshot() {
        let mut app = sample_app();
        app.page = Page::Config;
        let screen = screen(&app);
        assert!(screen.contains("Config"));
        assert!(screen.contains("fetch_interval"));
        assert!(screen.contains("Monitoring"));
        assert!(screen.contains("Uploads"));
        assert!(screen.contains("How often monitors are fetched"));
    }

    #[test]
    fn config_edit_applies_text() {
        let mut app = sample_app();
        app.page = Page::Config;
        let area = Rect::new(0, 0, 110, 24);
        let mut config_hit = false;
        for row in 0..area.height {
            for column in 0..area.width {
                if let Some(Hit::Config(1)) = hit_test(area, &app, column, row) {
                    config_hit = true;
                }
            }
        }
        assert!(config_hit);
        app.select(Page::Config, 0);
        let enter = ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Enter,
            ratatui::crossterm::event::KeyModifiers::NONE,
        );
        assert!(app.on_key(enter).is_none());
        assert!(app.editing.is_some());
        for character in ['3', '0', 's'] {
            let key = ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Char(character),
                ratatui::crossterm::event::KeyModifiers::NONE,
            );
            app.on_key(key);
        }
        let action = app.on_key(enter);
        match action {
            Some(crate::app::Action::SetConfig { key, value }) => {
                assert_eq!(key, "fetch_interval");
                assert_eq!(value, "2m30s");
            }
            _ => panic!("expected set config action"),
        }
    }

    fn press(
        app: &mut App,
        code: ratatui::crossterm::event::KeyCode,
    ) -> Option<crate::app::Action> {
        app.on_key(ratatui::crossterm::event::KeyEvent::new(
            code,
            ratatui::crossterm::event::KeyModifiers::NONE,
        ))
    }

    #[test]
    fn editing_none_value_starts_empty() {
        let mut app = sample_app();
        app.config.settings.push(ConfigSetting {
            key: "stream_reconnect_delay".to_string(),
            category: "Monitoring".to_string(),
            description: "How long to wait for a continuation".to_string(),
            value: "none".to_string(),
            default: "none".to_string(),
            is_list: false,
        });
        app.page = Page::Config;
        app.select(Page::Config, 3);
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        assert_eq!(app.editing.as_ref().unwrap().input.text(), "");
        for character in "30s".chars() {
            press(
                &mut app,
                ratatui::crossterm::event::KeyCode::Char(character),
            );
        }
        match press(&mut app, ratatui::crossterm::event::KeyCode::Enter) {
            Some(crate::app::Action::SetConfig { key, value }) => {
                assert_eq!(key, "stream_reconnect_delay");
                assert_eq!(value, "30s");
            }
            _ => panic!("expected set config action"),
        }
    }

    #[test]
    fn monitor_editor_adds_removes_and_saves() {
        let mut app = sample_app();
        app.page = Page::Config;
        app.select(Page::Config, 1);
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        assert_eq!(
            app.monitor_editor.as_ref().unwrap().entries,
            vec!["twitch:alice".to_string()]
        );

        press(&mut app, ratatui::crossterm::event::KeyCode::Char('a'));
        assert!(matches!(
            app.monitor_editor.as_ref().unwrap().adding,
            Some(crate::app::AddFlow::PickPlatform { selected: 0 })
        ));
        press(&mut app, ratatui::crossterm::event::KeyCode::Char('j'));
        assert!(matches!(
            app.monitor_editor.as_ref().unwrap().adding,
            Some(crate::app::AddFlow::PickPlatform { selected: 1 })
        ));
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        match &app.monitor_editor.as_ref().unwrap().adding {
            Some(crate::app::AddFlow::Username { platform, .. }) => {
                assert_eq!(platform, "twitch");
            }
            _ => panic!("expected username entry"),
        }
        press(&mut app, ratatui::crossterm::event::KeyCode::Esc);
        assert!(app.monitor_editor.as_ref().unwrap().adding.is_none());

        press(&mut app, ratatui::crossterm::event::KeyCode::Char('a'));
        press(&mut app, ratatui::crossterm::event::KeyCode::Enter);
        for character in "bob".chars() {
            press(
                &mut app,
                ratatui::crossterm::event::KeyCode::Char(character),
            );
        }
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        assert_eq!(
            app.monitor_editor.as_ref().unwrap().entries,
            vec!["twitch:alice".to_string(), "kick:bob".to_string()]
        );

        press(&mut app, ratatui::crossterm::event::KeyCode::Char('a'));
        press(&mut app, ratatui::crossterm::event::KeyCode::Char('j'));
        press(&mut app, ratatui::crossterm::event::KeyCode::Enter);
        for character in "alice".chars() {
            press(
                &mut app,
                ratatui::crossterm::event::KeyCode::Char(character),
            );
        }
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        assert!(app.monitor_editor.as_ref().unwrap().adding.is_some());
        assert!(app.monitor_editor.as_ref().unwrap().error.is_some());
        press(&mut app, ratatui::crossterm::event::KeyCode::Esc);
        assert!(app.monitor_editor.as_ref().unwrap().adding.is_none());

        press(&mut app, ratatui::crossterm::event::KeyCode::Char('d'));
        assert_eq!(
            app.monitor_editor.as_ref().unwrap().entries,
            vec!["twitch:alice".to_string()]
        );
        match press(&mut app, ratatui::crossterm::event::KeyCode::Enter) {
            Some(crate::app::Action::SetConfig { key, value }) => {
                assert_eq!(key, "monitors");
                assert_eq!(value, "twitch:alice");
            }
            _ => panic!("expected set monitors action"),
        }
    }

    #[test]
    fn monitor_editor_falls_back_to_free_form_without_platforms() {
        let mut app = sample_app();
        app.platforms.clear();
        app.page = Page::Config;
        app.select(Page::Config, 1);
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        press(&mut app, ratatui::crossterm::event::KeyCode::Char('a'));
        assert!(matches!(
            app.monitor_editor.as_ref().unwrap().adding,
            Some(crate::app::AddFlow::FreeForm(_))
        ));
        for character in "custom:user".chars() {
            press(
                &mut app,
                ratatui::crossterm::event::KeyCode::Char(character),
            );
        }
        assert!(press(&mut app, ratatui::crossterm::event::KeyCode::Enter).is_none());
        assert_eq!(
            app.monitor_editor.as_ref().unwrap().entries,
            vec!["twitch:alice".to_string(), "custom:user".to_string()]
        );
    }

    #[test]
    fn hit_test_finds_nav_and_rows() {
        let mut app = sample_app();
        let area = Rect::new(0, 0, 110, 24);
        let mut nav_status = false;
        let mut nav_history = false;
        let mut monitor = false;
        for row in 0..area.height {
            for column in 0..area.width {
                match hit_test(area, &app, column, row) {
                    Some(Hit::Nav(Page::Status)) => nav_status = true,
                    Some(Hit::Nav(Page::History)) => nav_history = true,
                    Some(Hit::Monitor(0)) => monitor = true,
                    _ => {}
                }
            }
        }
        assert!(nav_status);
        assert!(nav_history);
        assert!(monitor);

        app.page = Page::History;
        let mut history = false;
        for row in 0..area.height {
            for column in 0..area.width {
                if let Some(Hit::History(0)) = hit_test(area, &app, column, row) {
                    history = true;
                }
            }
        }
        assert!(history);
    }
}
