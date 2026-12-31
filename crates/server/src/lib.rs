mod client;
mod model;
mod reporter;
mod server;

pub use client::{Client, ClientError, Incoming, connect};
pub use model::{ENDPOINT_FILE, Event, EventKind, MonitorView, Phase, Snapshot, Update};
pub use reporter::Reporter;
pub use server::{ServerGuard, serve};

use std::path::PathBuf;

pub fn default_endpoint_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("stream_recorder")
        .join(ENDPOINT_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_endpoint() -> PathBuf {
        std::env::temp_dir().join(format!(
            "stream-recorder-server-test-{}.json",
            uuid::Uuid::new_v4()
        ))
    }

    #[tokio::test]
    async fn streams_snapshot_and_updates() {
        let reporter = Reporter::new();
        let path = temp_endpoint();
        let guard = serve(reporter.clone(), path.clone()).await.unwrap();

        reporter.upsert_monitor(MonitorView::new("twitch", "alice"));
        reporter.event(EventKind::App, None, "started");

        let (snapshot, mut client) = connect(&path).await.unwrap();
        assert_eq!(snapshot.monitors.len(), 1);
        assert_eq!(snapshot.monitors[0].monitor, "twitch:alice");
        assert_eq!(snapshot.events.len(), 1);

        reporter.event(EventKind::Live, Some("twitch:alice"), "Went live");
        let incoming = tokio::time::timeout(Duration::from_secs(2), client.next())
            .await
            .expect("timed out waiting for update")
            .unwrap();
        match incoming {
            Incoming::Update(Update::Event { event }) => {
                assert_eq!(event.message, "Went live");
                assert_eq!(event.monitor.as_deref(), Some("twitch:alice"));
            }
            _ => panic!("expected event update"),
        }

        drop(guard);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn missing_endpoint_is_unavailable() {
        let path = temp_endpoint();
        let error = connect(&path).await.err().expect("expected error");
        assert!(matches!(error, ClientError::Unavailable(_)));
    }
}
