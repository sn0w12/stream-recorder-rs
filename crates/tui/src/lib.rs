mod app;
mod ui;

use app::{Action, App};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event as CrosstermEvent, KeyEvent, MouseButton,
    MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use server::{Client, Incoming};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

enum Input {
    Key(KeyEvent),
    Mouse(MouseEvent),
}

struct RestoreGuard;

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
        ratatui::restore();
    }
}

pub async fn run() -> anyhow::Result<()> {
    let endpoint = server::default_endpoint_path();
    let mut terminal = ratatui::init();
    execute!(std::io::stdout(), EnableMouseCapture)?;
    let _guard = RestoreGuard;
    run_loop(&mut terminal, endpoint).await
}

async fn run_loop(
    terminal: &mut ratatui::DefaultTerminal,
    endpoint: PathBuf,
) -> anyhow::Result<()> {
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<Input>();
    std::thread::spawn(move || {
        loop {
            match event::poll(Duration::from_millis(50)) {
                Ok(true) => match event::read() {
                    Ok(CrosstermEvent::Key(key)) => {
                        if input_tx.send(Input::Key(key)).is_err() {
                            break;
                        }
                    }
                    Ok(CrosstermEvent::Mouse(mouse)) => {
                        if input_tx.send(Input::Mouse(mouse)).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                },
                Ok(false) => {
                    if input_tx.is_closed() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut app = App::new();
    let mut client: Option<Client> = None;
    let mut next_connect = Instant::now();
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if client.is_none() && Instant::now() >= next_connect {
            match server::connect(&endpoint).await {
                Ok((snapshot, connected)) => {
                    app.apply_snapshot(snapshot);
                    app.set_connected();
                    client = Some(connected);
                }
                Err(error) => {
                    app.set_waiting(error.to_string());
                    next_connect = Instant::now() + Duration::from_secs(2);
                }
            }
        }

        terminal.draw(|frame| ui::draw(frame, &app))?;

        tokio::select! {
            input = input_rx.recv() => {
                match input {
                    Some(Input::Key(key)) => {
                        if let Some(action) = app.on_key(key) {
                            handle_action(&mut app, &mut client, action).await;
                        }
                    }
                    Some(Input::Mouse(mouse)) => {
                        let size = terminal.size()?;
                        let area = Rect::new(0, 0, size.width, size.height);
                        handle_mouse(&mut app, area, mouse);
                    }
                    None => break,
                }
            }
            incoming = next_incoming(&mut client) => {
                match incoming {
                    Some(Ok(Incoming::Snapshot(snapshot))) => app.apply_snapshot(snapshot),
                    Some(Ok(Incoming::Update(update))) => app.apply_update(update),
                    Some(Err(error)) => {
                        app.set_waiting(error.to_string());
                        client = None;
                        next_connect = Instant::now() + Duration::from_secs(2);
                    }
                    None => {}
                }
            }
            _ = ticker.tick() => app.on_tick(),
        }

        if app.should_quit {
            break;
        }
    }
    Ok(())
}

fn handle_mouse(app: &mut App, area: Rect, mouse: MouseEvent) {
    if app.editing.is_some() || app.monitor_editor.is_some() {
        return;
    }
    match mouse.kind {
        MouseEventKind::ScrollDown => app.scroll(1),
        MouseEventKind::ScrollUp => app.scroll(-1),
        MouseEventKind::Down(MouseButton::Left) => {
            match ui::hit_test(area, app, mouse.column, mouse.row) {
                Some(ui::Hit::Nav(page)) => app.page = page,
                Some(ui::Hit::Monitor(index)) => app.select(app::Page::Status, index),
                Some(ui::Hit::History(index)) => app.select(app::Page::History, index),
                Some(ui::Hit::Config(index)) => app.select(app::Page::Config, index),
                None => {}
            }
        }
        _ => {}
    }
}

async fn handle_action(app: &mut App, client: &mut Option<Client>, action: Action) {
    let Some(active) = client.as_ref() else {
        let message = "not connected to a running instance".to_string();
        match action {
            Action::SetConfig { .. } => app.edit_error = Some(message),
            Action::ResetConfig { .. } => app.config_notice = Some(message),
        }
        return;
    };
    match action {
        Action::SetConfig { key, value } => match active.set_config(&key, &value).await {
            Ok(snapshot) => app.apply_config(snapshot),
            Err(server::ClientError::Rejected(message)) => app.reject_action(message),
            Err(error) => app.reject_action(error.to_string()),
        },
        Action::ResetConfig { key } => match active.reset_config(&key).await {
            Ok(snapshot) => app.apply_config(snapshot),
            Err(server::ClientError::Rejected(message)) => app.config_notice = Some(message),
            Err(error) => app.config_notice = Some(error.to_string()),
        },
    }
}

async fn next_incoming(
    client: &mut Option<Client>,
) -> Option<Result<Incoming, server::ClientError>> {
    match client {
        Some(client) => Some(client.next().await),
        None => std::future::pending().await,
    }
}
