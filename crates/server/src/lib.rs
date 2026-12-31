mod client;
mod model;
mod reporter;
mod server;

pub use client::{Client, ClientError, Incoming, connect};
pub use model::{
    ApiError, ConfigSetting, ConfigSnapshot, ENDPOINT_FILE, Event, EventKind, MonitorView, Phase,
    PlatformInfo, Snapshot, Update,
};
pub use reporter::Reporter;
pub use server::{ConfigBackend, ServerGuard, serve};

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
    use std::sync::Arc;
    use std::time::Duration;

    struct TestConfig;

    impl ConfigBackend for TestConfig {
        fn snapshot(&self) -> ConfigSnapshot {
            ConfigSnapshot {
                path: "test.toml".to_string(),
                settings: vec![ConfigSetting {
                    key: "fetch_interval".to_string(),
                    category: "Monitoring".to_string(),
                    description: "How often monitors are fetched".to_string(),
                    value: "2m".to_string(),
                    default: "2m".to_string(),
                    is_list: false,
                }],
            }
        }

        fn set(&self, key: &str, value: &str) -> Result<ConfigSnapshot, String> {
            if key != "fetch_interval" {
                return Err(format!("Unknown key: {}", key));
            }
            if value.is_empty() {
                return Err("Invalid value".to_string());
            }
            let mut snapshot = self.snapshot();
            snapshot.settings[0].value = value.to_string();
            Ok(snapshot)
        }

        fn reset(&self, key: &str) -> Result<ConfigSnapshot, String> {
            if key != "fetch_interval" {
                return Err(format!("Unknown key: {}", key));
            }
            Ok(self.snapshot())
        }

        fn platforms(&self) -> Vec<PlatformInfo> {
            vec![PlatformInfo {
                id: "twitch".to_string(),
                name: "Twitch".to_string(),
            }]
        }
    }

    fn temp_endpoint() -> PathBuf {
        std::env::temp_dir().join(format!(
            "stream-recorder-server-test-{}.json",
            uuid::Uuid::new_v4()
        ))
    }

    async fn start(reporter: Reporter, path: PathBuf) -> ServerGuard {
        reporter.set_config(TestConfig.snapshot());
        serve(reporter, path, Arc::new(TestConfig)).await.unwrap()
    }

    #[tokio::test]
    async fn streams_snapshot_and_updates() {
        let reporter = Reporter::new();
        let path = temp_endpoint();
        let guard = start(reporter.clone(), path.clone()).await;

        reporter.upsert_monitor(MonitorView::new("twitch", "alice"));
        reporter.event(EventKind::App, None, "started");

        let (snapshot, mut client) = connect(&path).await.unwrap();
        assert_eq!(snapshot.monitors.len(), 1);
        assert_eq!(snapshot.monitors[0].monitor, "twitch:alice");
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.platforms.len(), 1);
        assert_eq!(snapshot.platforms[0].id, "twitch");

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
    async fn updates_config_through_client() {
        let reporter = Reporter::new();
        let path = temp_endpoint();
        let guard = start(reporter.clone(), path.clone()).await;

        let (snapshot, mut client) = connect(&path).await.unwrap();
        assert_eq!(snapshot.config.settings.len(), 1);

        let updated = client.set_config("fetch_interval", "30s").await.unwrap();
        assert_eq!(updated.settings[0].value, "30s");
        let incoming = tokio::time::timeout(Duration::from_secs(2), client.next())
            .await
            .expect("timed out waiting for config update")
            .unwrap();
        match incoming {
            Incoming::Update(Update::Config { config }) => {
                assert_eq!(config.settings[0].value, "30s");
            }
            _ => panic!("expected config update"),
        }

        let error = client.set_config("fetch_interval", "").await.err().unwrap();
        assert!(matches!(error, ClientError::Rejected(_)));

        let reset = client.reset_config("fetch_interval").await.unwrap();
        assert_eq!(reset.settings[0].value, "2m");

        drop(guard);
    }

    #[tokio::test]
    async fn missing_endpoint_is_unavailable() {
        let path = temp_endpoint();
        let error = connect(&path).await.err().expect("expected error");
        assert!(matches!(error, ClientError::Unavailable(_)));
    }
}
