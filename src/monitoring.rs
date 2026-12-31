use crate::config::Config;
use crate::platform::PlatformConfig;
use crate::stream::messages::send_program_error_webhook;
use crate::stream::monitor::monitor_stream;
use crate::utils::split_monitor_reference;
use anyhow::Result;
use chrono::Utc;
use server::{EventKind, MonitorView, Phase, Reporter};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio::time::sleep;

const MONITOR_RETRY_DELAY: Duration = Duration::from_secs(60);

fn retry_time(delay: Duration) -> chrono::DateTime<Utc> {
    Utc::now() + chrono::Duration::from_std(delay).unwrap_or_default()
}

enum MonitorFailure {
    Retryable(Instant),
    Permanent,
}

enum SpawnOutcome {
    Started(JoinHandle<()>),
    RetryableFailure(String),
    PermanentFailure(String),
}

pub struct MonitorSupervisor {
    platforms: Vec<PlatformConfig>,
    cli_token: Option<String>,
    active_monitors: HashMap<String, JoinHandle<()>>,
    failed_monitors: HashMap<String, MonitorFailure>,
    last_monitors: Vec<String>,
    last_reload_error: Option<String>,
    reporter: Reporter,
}

impl MonitorSupervisor {
    pub fn new(
        platforms: Vec<PlatformConfig>,
        cli_token: Option<String>,
        reporter: Reporter,
    ) -> Self {
        Self {
            platforms,
            cli_token,
            active_monitors: HashMap::new(),
            failed_monitors: HashMap::new(),
            last_monitors: Vec::new(),
            last_reload_error: None,
            reporter,
        }
    }

    pub async fn run(mut self) -> Result<()> {
        self.reconcile(Config::get().get_monitors()).await?;

        if self.active_monitors.is_empty() {
            println!("No monitors configured. Waiting for config updates...");
        }

        let mut reload_interval = tokio::time::interval(Duration::from_secs(2));
        let shutdown = tokio::signal::ctrl_c();
        tokio::pin!(shutdown);

        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = reload_interval.tick() => {
                    self.reload_and_reconcile().await;
                }
            }
        }

        self.shutdown();
        Ok(())
    }

    async fn reload_and_reconcile(&mut self) {
        match Config::reload() {
            Ok(config) => {
                if self.last_reload_error.take().is_some() {
                    self.reporter.set_config_error(None);
                }
                self.reporter.set_config(Config::ui_snapshot());
                let monitors = config.get_monitors();
                let now = Instant::now();
                let monitor_exited = self
                    .active_monitors
                    .iter()
                    .any(|(monitor, handle)| monitors.contains(monitor) && handle.is_finished());
                let retry_due = monitors.iter().any(|monitor| {
                    if self.active_monitors.contains_key(monitor) {
                        return false;
                    }
                    match self.failed_monitors.get(monitor) {
                        Some(MonitorFailure::Permanent) => false,
                        Some(MonitorFailure::Retryable(retry_at)) => now >= *retry_at,
                        None => true,
                    }
                });
                if (monitors != self.last_monitors || monitor_exited || retry_due)
                    && let Err(error) = self.reconcile(monitors).await
                {
                    eprintln!("Error updating monitored users: {}", error);
                    send_program_error_webhook(
                        config.get_discord_webhook_url().as_deref(),
                        "Monitor reconciliation failed",
                        &format!(
                            "Failed to update monitored users after a config reload.\n\n{error}"
                        ),
                    )
                    .await;
                }
            }
            Err(error) => {
                let message = error.to_string();
                eprintln!("Error reloading config: {}", message);
                if self.last_reload_error.as_deref() != Some(message.as_str()) {
                    self.last_reload_error = Some(message.clone());
                    self.reporter.set_config_error(Some(message.clone()));
                    self.reporter.event(
                        EventKind::Error,
                        None,
                        format!("Config reload failed: {}", message),
                    );
                    let config = Config::get();
                    send_program_error_webhook(
                        config.get_discord_webhook_url().as_deref(),
                        "Configuration reload failed",
                        &format!(
                            "The running process could not reload `config.toml` and kept the previous configuration.\n\n{message}"
                        ),
                    )
                    .await;
                }
            }
        }
    }

    async fn reconcile(&mut self, desired_monitors: Vec<String>) -> Result<()> {
        let desired_set: HashSet<String> = desired_monitors.iter().cloned().collect();

        let active_keys: Vec<String> = self.active_monitors.keys().cloned().collect();
        for monitor in active_keys {
            let exited = self
                .active_monitors
                .get(&monitor)
                .is_some_and(|handle| handle.is_finished());
            if (!desired_set.contains(&monitor) || exited)
                && let Some(handle) = self.active_monitors.remove(&monitor)
            {
                handle.abort();
                let reason = if exited {
                    "Monitor task exited unexpectedly"
                } else {
                    "Monitor stopped (removed from config)"
                };
                self.reporter
                    .event(EventKind::Monitor, Some(&monitor), reason);
                self.reporter.remove_monitor(&monitor);
            }
        }
        let dropped_failed: Vec<String> = self
            .failed_monitors
            .keys()
            .filter(|monitor| !desired_set.contains(*monitor))
            .cloned()
            .collect();
        for monitor in dropped_failed {
            self.failed_monitors.remove(&monitor);
            self.reporter.remove_monitor(&monitor);
        }

        let spawn_delay = Config::get().get_monitor_spawn_delay();
        for monitor in &desired_monitors {
            if self.active_monitors.contains_key(monitor) {
                continue;
            }
            match self.failed_monitors.get(monitor) {
                Some(MonitorFailure::Permanent) => continue,
                Some(MonitorFailure::Retryable(retry_at)) if Instant::now() < *retry_at => continue,
                _ => {}
            }

            let (platform_id, username) = match split_monitor_reference(monitor) {
                Ok(pair) => pair,
                Err(_) => (String::new(), monitor.clone()),
            };
            let mut view = MonitorView::new(platform_id, username);
            view.monitor = monitor.clone();
            self.reporter.upsert_monitor(view);

            match self.spawn_monitor_task(monitor).await {
                SpawnOutcome::Started(handle) => {
                    self.failed_monitors.remove(monitor);
                    self.active_monitors.insert(monitor.clone(), handle);
                    self.reporter
                        .event(EventKind::Monitor, Some(monitor), "Monitor started");
                }
                SpawnOutcome::RetryableFailure(message) => {
                    let retry_at = retry_time(MONITOR_RETRY_DELAY);
                    self.failed_monitors.insert(
                        monitor.clone(),
                        MonitorFailure::Retryable(Instant::now() + MONITOR_RETRY_DELAY),
                    );
                    self.reporter.update_monitor(monitor, |view| {
                        view.phase = Phase::Retrying;
                        view.next_check_at = Some(retry_at);
                        view.error = Some(message.clone());
                    });
                    self.reporter.event(
                        EventKind::Monitor,
                        Some(monitor),
                        format!("Monitor will retry: {}", message),
                    );
                }
                SpawnOutcome::PermanentFailure(message) => {
                    self.failed_monitors
                        .insert(monitor.clone(), MonitorFailure::Permanent);
                    self.reporter.update_monitor(monitor, |view| {
                        view.phase = Phase::Failed;
                        view.next_check_at = None;
                        view.error = Some(message.clone());
                    });
                    self.reporter
                        .event(EventKind::Error, Some(monitor), message);
                }
            }

            sleep(spawn_delay).await;
        }

        self.last_monitors = desired_monitors;
        Ok(())
    }

    async fn spawn_monitor_task(&self, monitor: &str) -> SpawnOutcome {
        let (platform_id, username) = match split_monitor_reference(monitor) {
            Ok(pair) => pair,
            Err(_) => {
                eprintln!("Malformed monitor string '{}', skipping.", monitor);
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Monitor failed to start",
                    &format!(
                        "Configured monitor `{monitor}` is malformed. Expected the format `platform_id:username`."
                    ),
                )
                .await;
                return SpawnOutcome::PermanentFailure(format!(
                    "Malformed monitor string '{}'",
                    monitor
                ));
            }
        };

        let platform = match PlatformConfig::find_by_id(&self.platforms, &platform_id) {
            Some(platform) => platform.clone(),
            None => {
                eprintln!(
                    "Unknown platform '{}' for monitor '{}', skipping.",
                    platform_id, monitor
                );
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Monitor failed to start",
                    &format!("Monitor `{monitor}` references unknown platform `{platform_id}`."),
                )
                .await;
                return SpawnOutcome::PermanentFailure(format!(
                    "Unknown platform '{}' for monitor '{}'",
                    platform_id, monitor
                ));
            }
        };

        let token = match self.resolve_token(&platform) {
            Ok(token) => token,
            Err(error) => {
                eprintln!(
                    "Error getting token for platform '{}' while starting '{}': {}",
                    platform_id, monitor, error
                );
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Monitor failed to start",
                    &format!(
                        "Unable to resolve credentials for monitor `{monitor}` on platform `{platform_id}`.\n\n{error}"
                    ),
                )
                .await;
                return SpawnOutcome::RetryableFailure(format!(
                    "Error getting token for platform '{}' while starting '{}': {}",
                    platform_id, monitor, error
                ));
            }
        };

        let username = username.clone();
        let reporter = self.reporter.clone();
        let handle = tokio::spawn(async move {
            monitor_stream(&username, &platform, &token, reporter).await;
        });

        SpawnOutcome::Started(handle)
    }

    fn resolve_token(&self, platform: &PlatformConfig) -> Result<String> {
        if let Some(token) = self.cli_token.clone() {
            return Ok(token);
        }

        if let Some(token_name) = &platform.token_name {
            crate::utils::get_token_by_name(token_name).ok_or_else(|| {
				anyhow::anyhow!(
					"No token found for platform '{}' (key: '{}'). Save it with 'token save-platform {} <token>'.",
					platform.id,
					token_name,
					platform.id
				)
			})
        } else {
            Ok(String::new())
        }
    }

    fn shutdown(mut self) {
        for (_, handle) in self.active_monitors.drain() {
            handle.abort();
        }
    }
}
