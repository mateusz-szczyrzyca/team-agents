//! Call persistence through the daemon's error-noting store wrapper.

#[cfg(test)]
mod tests {
    use agent_core::{config::Secrets, history::MaxTextBytes, log::LogLevel};
    use agent_runtime::{
        clock::{SharedClock, SystemClock},
        git::{CommitIdentity, Git},
        history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Noting, Setup, TracingReporter},
    };
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[tokio::test]
    async fn noting_records_and_retains_calls() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("history.db");
        let store = Noting::new(HistoryDb::open(&path, MaxTextBytes::default())?);
        let started = History::start(
            store,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: DEFAULT_QUEUE,
            },
        )?;
        let layer = HistoryLayer::new(
            LogLevel::Info,
            SharedClock::new(SystemClock),
            Secrets::default(),
            Some(started.history.clone()),
        );
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
        let git = Git::new(
            dir.path().to_str().unwrap().parse()?,
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        )
        .without_ambient_config();
        // A missing repository is still a completed process whose call must be retained.
        let error = git.local_branches().with_subscriber(dispatch).await.unwrap_err();
        assert!(matches!(error, agent_runtime::git::GitError::Failed { .. }));
        started.history.flush();
        let db = rusqlite::Connection::open(&path)?;
        let count: i64 = db.query_row("SELECT count(*) FROM outside_calls", [], |row| row.get(0))?;
        assert_eq!(count, 1, "Noting forwards call insertion");
        db.execute("UPDATE outside_calls SET at='2026-11-15T12:00:00Z'", [])?;
        db.execute("INSERT INTO outside_calls(at,tool,operation,args,duration_ms,outcome,stdout,stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-16T12:00:00Z','git','boundary','[]',0,'ok','',0,'',0)", [])?;
        started.history.retain_calls("2026-11-16T12:00:00Z".parse()?);
        started.history.flush();
        let operations: Vec<String> = db
            .prepare("SELECT operation FROM outside_calls ORDER BY id")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(operations, ["boundary"], "Noting forwards exclusive retention");
        started.writer.close()?;
        Ok(())
    }
}
