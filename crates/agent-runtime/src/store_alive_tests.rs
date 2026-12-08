//! Heartbeat files remain optional and survive atomic replacement.
use super::*;

fn home(dir: &tempfile::TempDir) -> Home {
    Home::new(&dir.path().to_str().unwrap().parse().unwrap())
}

#[tokio::test]
async fn alive_missing_garbage_unreadable_and_valid_files() {
    let dir = tempfile::tempdir().unwrap();
    let home = home(&dir);
    assert_eq!(home.daemon_alive_file(), dir.path().join("daemon.alive"));
    assert_eq!(home.read_alive().await, None);
    std::fs::write(home.daemon_alive_file(), "garbage ☃\n").unwrap();
    assert_eq!(home.read_alive().await, None);
    std::fs::remove_file(home.daemon_alive_file()).unwrap();
    std::fs::create_dir(home.daemon_alive_file()).unwrap();
    assert_eq!(home.read_alive().await, None);
    std::fs::remove_dir(home.daemon_alive_file()).unwrap();
    let now: Timestamp = "2026-12-08T01:00:00Z".parse().unwrap();
    std::fs::write(home.daemon_alive_file(), format!("{now}\n")).unwrap();
    assert_eq!(home.read_alive().await, Some(now));
}

#[tokio::test]
async fn alive_write_replaces_the_whole_line_and_reports_write_failure() {
    let dir = tempfile::tempdir().unwrap();
    let home = home(&dir);
    let now: Timestamp = "2026-12-08T01:00:00Z".parse().unwrap();
    std::fs::write(home.daemon_alive_file(), "old contents longer than a timestamp\n").unwrap();
    home.write_alive(now).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(home.daemon_alive_file()).unwrap(),
        format!("{now}\n")
    );
    assert_eq!(home.read_alive().await, Some(now));
    std::fs::remove_file(home.daemon_alive_file()).unwrap();
    std::fs::create_dir(home.daemon_alive_file()).unwrap();
    assert!(
        matches!(home.write_alive(now).await, Err(crate::text_file::ReplaceError::Write { path, .. }) if path == home.daemon_alive_file())
    );
}

/// Counts warning events from the heartbeat reader under a scoped subscriber.
#[derive(Clone, Debug, Default)]
struct HeartbeatWarnings {
    /// Number of warnings observed by this test only.
    count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for HeartbeatWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[tokio::test]
async fn alive_warns_only_for_unreadable_or_unparsable_files() {
    use tracing_subscriber::prelude::*;

    crate::history::ensure_scoped_callsites();
    let warnings = HeartbeatWarnings::default();
    let count = std::sync::Arc::clone(&warnings.count);
    let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings));
    let dir = tempfile::tempdir().unwrap();
    let home = home(&dir);
    assert_eq!(home.read_alive().await, None);
    assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 0);
    std::fs::write(home.daemon_alive_file(), "garbage ☃\n").unwrap();
    assert_eq!(home.read_alive().await, None);
    assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1);
    std::fs::remove_file(home.daemon_alive_file()).unwrap();
    std::fs::create_dir(home.daemon_alive_file()).unwrap();
    assert_eq!(home.read_alive().await, None);
    assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 2);
    std::fs::remove_dir(home.daemon_alive_file()).unwrap();
    let now: Timestamp = "2026-12-08T01:00:00Z".parse().unwrap();
    home.write_alive(now).await.unwrap();
    assert_eq!(home.read_alive().await, Some(now));
    assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 2);
}
