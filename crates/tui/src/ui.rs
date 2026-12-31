use crate::app::{App, Connection, Page, clock, relative_future, relative_past};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, List, ListItem, ListState, Paragraph, Row, Table, TableState};
use server::{EventKind, MonitorView, Phase};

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
        Constraint::Length(3),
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
            "stream-recorder",
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )]),
    ];
    frame.render_widget(Paragraph::new(brand_lines), brand);

    let items = vec![ListItem::new("  Status"), ListItem::new("  History")];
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

fn kind_style(kind: EventKind) -> Style {
    let color = match kind {
        EventKind::Error => theme::RED,
        EventKind::Live => theme::ACCENT,
        EventKind::Recording => theme::GREEN,
        EventKind::Continuation => theme::YELLOW,
        EventKind::PostProcess => theme::CYAN,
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
