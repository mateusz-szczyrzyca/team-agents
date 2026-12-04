//! A rejected insert reports no call payload and does not stop the history writer.

#[cfg(test)]
mod tests {
    use agent_core::{config::Secrets, history::MaxTextBytes, log::LogLevel};
    use agent_runtime::{
        clock::{SharedClock, SystemClock},
        git::{CommitIdentity, Git, GitError},
        history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Setup, TracingReporter},
    };
    use std::sync::{Arc, Mutex};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[tokio::test]
    async fn rejected_call_reports_no_payload_and_writer_continues() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("history.db");
        let store = HistoryDb::open(&path, MaxTextBytes::default())?;
        let db = rusqlite::Connection::open(&path)?;
        db.execute_batch("CREATE TRIGGER reject_call BEFORE INSERT ON outside_calls BEGIN SELECT RAISE(FAIL,'sensitive-call-payload'); END;")?;
        let stderr = Arc::new(Mutex::new(Vec::new()));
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
        let sink = Arc::clone(&stderr);
        layer.with_stderr_sink(Arc::new(move |line| sink.lock().unwrap().push(line.to_owned())));
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
        let git = Git::new(
            dir.path().to_str().unwrap().parse()?,
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        )
        .without_ambient_config();
        let error = git
            .local_branches()
            .with_subscriber(dispatch.clone())
            .await
            .unwrap_err();
        assert!(matches!(error, GitError::Failed { .. }));
        started.history.flush();
        let count: i64 = db.query_row("SELECT count(*) FROM outside_calls", [], |row| row.get(0))?;
        assert_eq!(count, 0);
        db.execute_batch("DROP TRIGGER reject_call;")?;
        let error = git.local_branches().with_subscriber(dispatch).await.unwrap_err();
        assert!(matches!(error, GitError::Failed { .. }));
        started.history.flush();
        let count: i64 = db.query_row("SELECT count(*) FROM outside_calls", [], |row| row.get(0))?;
        assert_eq!(count, 1, "writer continues after rejected insert");
        let lines = stderr.lock().unwrap();
        let diagnostics: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with("the history"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            diagnostics,
            ["the history cannot keep a log entry: cannot write outside call"]
        );
        assert!(!lines.iter().any(|line| line.contains("sensitive-call-payload")));
        drop(lines);
        started.writer.close()?;
        Ok(())
    }
}
