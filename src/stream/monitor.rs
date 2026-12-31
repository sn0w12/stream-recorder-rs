use crate::config::Config;
use crate::extension::context::{ErrorContext, RecordingContext};
use crate::extension::{hooks, store};
use crate::platform::{PipelineOutcome, PlatformConfig};
use crate::stream::api::run_pipeline;
use crate::stream::messages::send_program_error_webhook;
use crate::stream::postprocess::post_process_session;
use crate::stream::recording::record_segment;
use crate::types::DurationValue;
use chrono::Utc;
use server::{EventKind, Phase, Reporter};
use std::path::Path;
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub use crate::stream::types::StreamInfo;

fn monitor_key(platform: &PlatformConfig, username: &str) -> String {
    format!("{}:{}", platform.id, username)
}

/// Monitors the stream for a specific user.
/// Runs a polling loop: records the stream when live; waits when offline.
/// If `stream_reconnect_delay` is configured, waits after each
/// recording to detect a continuation and merges all segments into one session.
pub async fn monitor_stream(
    username: &str,
    platform: &PlatformConfig,
    token: &str,
    reporter: Reporter,
) {
    let monitor = monitor_key(platform, username);

    loop {
        let fetch_interval = Config::get().get_fetch_interval();
        reporter.update_monitor(&monitor, |view| {
            view.phase = Phase::Checking;
            view.error = None;
            view.next_check_at = None;
        });

        let outcome = run_pipeline(username, platform, token).await;
        let checked_at = Utc::now();
        reporter.update_monitor(&monitor, |view| {
            view.last_checked_at = Some(checked_at);
        });

        match outcome {
            Ok(PipelineOutcome::Live(vars)) => {
                match StreamInfo::from_pipeline(username, platform, &vars) {
                    Some(stream_info) => {
                        let message = match stream_info.extracted.stream_title.as_deref() {
                            Some(title) if !title.is_empty() => format!("Went live: {}", title),
                            _ => "Went live".to_string(),
                        };
                        reporter.event(EventKind::Live, Some(&monitor), message);
                        record_session(stream_info, token, &reporter).await;
                    }
                    None => {
                        let message = "Pipeline returned Live but 'playback_url' was not extracted";
                        eprintln!("{message}");
                        reporter.event(EventKind::Error, Some(&monitor), message);
                        reporter.update_monitor(&monitor, |view| {
                            view.error = Some("missing playback_url".to_string());
                        });
                        let config = Config::get();
                        send_program_error_webhook(
                            config.get_discord_webhook_url().as_deref(),
                            "Live stream metadata was incomplete",
                            &format!(
                                "Platform `{}` reported `{}` as live, but the pipeline did not extract `playback_url`.",
                                platform.id, username
                            ),
                        )
                        .await;
                        hooks::on_error(None, None, ErrorContext::new("pipeline", message), None)
                            .await;
                    }
                }
            }
            Ok(PipelineOutcome::Offline) => {}
            Err(error) => {
                eprintln!("Error running pipeline for {}: {}", username, error);
                reporter.event(
                    EventKind::Error,
                    Some(&monitor),
                    format!("Pipeline check failed: {}", error),
                );
                reporter.update_monitor(&monitor, |view| {
                    view.error = Some(error.to_string());
                });
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Pipeline error",
                    &format!(
                        "Running the pipeline for `{}` on platform `{}` failed.\n\n{}",
                        username, platform.id, error
                    ),
                )
                .await;
                hooks::on_error(
                    None,
                    None,
                    ErrorContext::new(
                        "pipeline",
                        format!(
                            "Running the pipeline for `{}` on platform `{}` failed",
                            username, platform.id
                        ),
                    ),
                    None,
                )
                .await;
            }
        }

        let next_check =
            Utc::now() + chrono::Duration::from_std(fetch_interval).unwrap_or_default();
        reporter.update_monitor(&monitor, |view| {
            view.phase = Phase::Offline;
            view.detail = None;
            view.next_check_at = Some(next_check);
        });
        sleep(fetch_interval).await;
    }
}

/// Records one or more stream segments then spawns post-processing on the full session.
async fn record_session(stream_info: StreamInfo, token: &str, reporter: &Reporter) {
    let username = stream_info.username.clone();
    let platform = stream_info.platform.clone();
    let monitor = monitor_key(&platform, &username);
    let mut session_files = Vec::new();
    let mut session_info = stream_info.clone();
    let mut current_info = stream_info;
    let mut is_continuation = false;
    let session_id = uuid::Uuid::new_v4().to_string();
    store::ensure_session(&session_id);

    loop {
        match record_segment(
            &mut current_info,
            token,
            is_continuation,
            &session_id,
            reporter,
        )
        .await
        {
            Ok(Some(path)) => {
                let saved = Path::new(&path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&path)
                    .to_string();
                reporter.event(
                    EventKind::Recording,
                    Some(&monitor),
                    format!("Recording segment saved: {}", saved),
                );
                reporter.update_monitor(&monitor, |view| {
                    view.last_recorded_at = Some(Utc::now());
                });
                session_files.push(path);
                session_info = current_info.clone();
            }
            Ok(None) => {
                reporter.event(
                    EventKind::Recording,
                    Some(&monitor),
                    "Recording skipped or aborted by extension",
                );
                hooks::cleanup_session(&session_id);
                return;
            }
            Err(error) => {
                let label = if is_continuation {
                    "continuation"
                } else {
                    "stream"
                };
                eprintln!("Error recording {} for {}: {}", label, username, error);
                reporter.event(
                    EventKind::Error,
                    Some(&monitor),
                    format!("Recording the {} failed: {}", label, error),
                );
                reporter.update_monitor(&monitor, |view| {
                    view.error = Some(format!("Recording the {} failed: {}", label, error));
                });
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Recording failed",
                    &format!(
                        "Recording the {} for `{}` on platform `{}` failed.\n\n{}",
                        label, username, platform.id, error
                    ),
                )
                .await;
                hooks::on_error(
                    Some(&session_id),
                    Some(&current_info),
                    ErrorContext::new(
                        "recording",
                        format!("Recording the {} failed: {}", label, error),
                    ),
                    Some(RecordingContext {
                        is_continuation: Some(is_continuation),
                        ..RecordingContext::default()
                    }),
                )
                .await;
                break;
            }
        }

        let Some(delay) = Config::get().get_stream_reconnect_delay() else {
            break;
        };

        let segment_label = if is_continuation {
            "Continuation stream"
        } else {
            "Stream"
        };
        let window = DurationValue::from(delay).to_string();
        println!(
            "{} ended for {}. Waiting up to {} for a continuation...",
            segment_label, username, window
        );
        reporter.update_monitor(&monitor, |view| {
            view.phase = Phase::WaitingContinuation;
            view.detail = Some(format!("Waiting up to {} for a continuation", window));
        });
        reporter.event(
            EventKind::Continuation,
            Some(&monitor),
            format!("Waiting up to {} for a continuation", window),
        );

        let fetch_interval = Config::get().get_fetch_interval();
        match next_live_stream(&username, &platform, token, fetch_interval, delay, reporter).await {
            Some(next_info) => {
                println!(
                    "Continuation stream detected for {}, recording...",
                    username
                );
                reporter.event(
                    EventKind::Continuation,
                    Some(&monitor),
                    "Continuation stream detected",
                );
                current_info = next_info;
                is_continuation = true;
            }
            None => {
                reporter.event(
                    EventKind::Continuation,
                    Some(&monitor),
                    "No continuation detected",
                );
                break;
            }
        }
    }

    let error_info = session_info.clone();
    let error_session_id = session_id.clone();
    let file_count = session_files.len();
    reporter.update_monitor(&monitor, |view| {
        view.post_processing = true;
    });
    reporter.event(
        EventKind::PostProcess,
        Some(&monitor),
        format!("Post-processing {} file(s)", file_count),
    );
    let task_reporter = reporter.clone();
    let task_monitor = monitor.clone();
    tokio::spawn(async move {
        let result = post_process_session(session_info, session_files, session_id).await;
        task_reporter.update_monitor(&task_monitor, |view| {
            view.post_processing = false;
        });
        match result {
            Ok(()) => {
                task_reporter.event(
                    EventKind::PostProcess,
                    Some(&task_monitor),
                    format!("Post-processing finished for {} file(s)", file_count),
                );
            }
            Err(error) => {
                eprintln!("Error post-processing session: {}", error);
                task_reporter.event(
                    EventKind::Error,
                    Some(&task_monitor),
                    format!("Post-processing failed: {}", error),
                );
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Post-processing failed",
                    &format!(
                        "Post-processing failed for `{}` on platform `{}`.\n\n{}",
                        username, platform.id, error
                    ),
                )
                .await;
                hooks::on_error(
                    Some(&error_session_id),
                    Some(&error_info),
                    ErrorContext::new("postprocess", format!("Post-processing failed: {}", error)),
                    None,
                )
                .await;
            }
        }
    });
}

/// Polls the platform pipeline until the stream goes live again or the deadline passes.
async fn next_live_stream(
    username: &str,
    platform: &PlatformConfig,
    token: &str,
    fetch_interval: Duration,
    reconnect_window: Duration,
    reporter: &Reporter,
) -> Option<StreamInfo> {
    let monitor = monitor_key(platform, username);
    let deadline = Instant::now() + reconnect_window;

    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }

        let wait = fetch_interval.min(deadline - now);
        let wake_at = Utc::now() + chrono::Duration::from_std(wait).unwrap_or_default();
        reporter.update_monitor(&monitor, |view| {
            view.next_check_at = Some(wake_at);
        });
        sleep(wait).await;

        if Instant::now() >= deadline {
            return None;
        }

        let outcome = run_pipeline(username, platform, token).await;
        reporter.update_monitor(&monitor, |view| {
            view.last_checked_at = Some(Utc::now());
        });

        match outcome {
            Ok(PipelineOutcome::Live(vars)) => {
                if let Some(info) = StreamInfo::from_pipeline(username, platform, &vars) {
                    return Some(info);
                }
                let message = "Pipeline returned Live but 'playback_url' was not extracted";
                eprintln!("{message}");
                reporter.event(EventKind::Error, Some(&monitor), message);
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Continuation stream metadata was incomplete",
                    &format!(
                        "Platform `{}` reported `{}` as live during the continuation window, but the pipeline did not extract `playback_url`.",
                        platform.id, username
                    ),
                )
                .await;
                hooks::on_error(
                    None,
                    None,
                    ErrorContext::new(
                        "pipeline",
                        format!(
                            "Pipeline returned Live for `{}` on `{}` without playback_url during the continuation window",
                            username, platform.id
                        ),
                    ),
                    None,
                )
                .await;
            }
            Ok(PipelineOutcome::Offline) => {}
            Err(error) => {
                eprintln!(
                    "Error running pipeline for {} during continuation window: {}",
                    username, error
                );
                reporter.event(
                    EventKind::Error,
                    Some(&monitor),
                    format!(
                        "Pipeline check failed during continuation window: {}",
                        error
                    ),
                );
                let config = Config::get();
                send_program_error_webhook(
                    config.get_discord_webhook_url().as_deref(),
                    "Pipeline error during continuation window",
                    &format!(
                        "Running the pipeline for `{}` on platform `{}` failed during the continuation window.\n\n{}",
                        username, platform.id, error
                    ),
                )
                .await;
                hooks::on_error(
                    None,
                    None,
                    ErrorContext::new(
                        "pipeline",
                        format!(
                            "Pipeline failed during the continuation window for platform `{}`",
                            platform.id
                        ),
                    ),
                    None,
                )
                .await;
            }
        }
    }
}
