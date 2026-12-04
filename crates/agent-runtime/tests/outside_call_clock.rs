//! Recording an outside call leaves the daemon's injected clock alone.
#[cfg(test)]
mod clock {
    use agent_core::{
        config::{AbsolutePath, Secrets},
        history::MaxTextBytes,
        ids::Clock,
        log::LogLevel,
        state::Timestamp,
    };
    use agent_runtime::{
        clock::SharedClock,
        git::{CommitIdentity, Git},
        history::{History, HistoryDb, HistoryLayer, Setup, TracingReporter},
    };
    use std::{
        num::NonZeroUsize,
        str::FromStr,
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
    };
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    /// A clock that counts its readings, as a clock that moves with every reading would.
    #[derive(Debug, Clone, Default)]
    struct Counting(Arc<AtomicU32>);
    impl Clock for Counting {
        fn now(&self) -> time::UtcDateTime {
            self.0.fetch_add(1, Ordering::SeqCst);
            "2001-01-01T00:00:00Z".parse::<Timestamp>().unwrap().as_utc()
        }
    }

    // Rule: the journal observes a call; it never advances the clock that the daemon's decisions are made with.
    #[tokio::test]
    async fn recording_a_call_does_not_read_the_daemon_clock() {
        let dir = tempfile::tempdir().unwrap();
        let initialized = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .output()
            .unwrap();
        assert!(initialized.status.success());
        let path = dir.path().join("history.db");
        let started = History::start(
            HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(256).unwrap(),
            },
        )
        .unwrap();
        let clock = Counting::default();
        let layer = HistoryLayer::new(
            LogLevel::Info,
            SharedClock::new(clock.clone()),
            Secrets::default(),
            Some(started.history.clone()),
        );
        let git = Git::new(
            AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap(),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        )
        .without_ambient_config();
        let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

        git.local_branches().with_subscriber(dispatch).await.unwrap();

        started.history.flush();
        let rows: i64 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT count(*) FROM outside_calls", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1, "the call is recorded");
        assert_eq!(clock.0.load(Ordering::SeqCst), 0, "readings of the daemon clock");
    }
}
