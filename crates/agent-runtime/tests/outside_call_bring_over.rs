//! A bring-over of a worker's commit records its scratch-index call `git update-index` in `outside_calls`, as every
//! other git call of the daemon is recorded.

#[cfg(test)]
mod bring_over_calls {
    use agent_core::{
        config::{AbsolutePath, Config, Secrets},
        history::MaxTextBytes,
        ids::{Clock, RoundId, TaskId},
        log::LogLevel,
        state::{CommitId, Timestamp},
    };
    use agent_runtime::{
        clock::SharedClock,
        git::{BringOver, CommitIdentity, Git},
        history::{History, HistoryDb, HistoryLayer, Setup, TracingReporter},
    };
    use std::{
        num::NonZeroUsize,
        path::{Path, PathBuf},
        process::Command,
        str::FromStr,
        sync::Arc,
    };
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[derive(Debug)]
    struct Fixed;
    impl Clock for Fixed {
        fn now(&self) -> time::UtcDateTime {
            "2026-12-03T12:00:00Z".parse::<Timestamp>().unwrap().as_utc()
        }
    }

    /// Runs real git for the setup of the test and returns its output without the last line break.
    fn raw(dir: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()?;
        if !output.status.success() {
            return Err(format!("git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr)).into());
        }
        Ok(String::from_utf8(output.stdout)?.trim_end_matches('\n').to_owned())
    }

    fn write(repo: &Path, name: &str, bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
        let file = repo.join(name);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(file, bytes)?;
        Ok(())
    }

    /// A repository on `main` whose base commit holds `guide.md`, and a `worker` branch that changes it.
    fn repository_with_worker_commit(tmp: &Path) -> Result<(PathBuf, CommitId), Box<dyn std::error::Error>> {
        let repo = tmp.join("repo");
        std::fs::create_dir(&repo)?;
        raw(&repo, &["init", "-q", "-b", "main"])?;
        write(&repo, "guide.md", b"one\n")?;
        raw(&repo, &["add", "-A"])?;
        raw(&repo, &["commit", "-q", "-m", "base"])?;
        let base = raw(&repo, &["rev-parse", "HEAD"])?;
        raw(&repo, &["switch", "-q", "-c", "worker", &base])?;
        write(&repo, "guide.md", b"one\ntwo\n")?;
        raw(&repo, &["add", "-A"])?;
        raw(&repo, &["commit", "-q", "-m", "the worker's step"])?;
        let worker = CommitId::from_str(&raw(&repo, &["rev-parse", "HEAD"])?)?;
        raw(&repo, &["switch", "-q", "main"])?;
        Ok((repo, worker))
    }

    #[tokio::test]
    async fn bring_over_records_its_update_index_call() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let (repo, worker) = repository_with_worker_commit(tmp.path())?;
        let history_dir = tempfile::tempdir()?;
        let db = HistoryDb::open(&history_dir.path().join("history.db"), MaxTextBytes::default())?;
        let started = History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(256).unwrap(),
            },
        )?;
        let layer = HistoryLayer::new(
            LogLevel::Info,
            SharedClock::new(Fixed),
            Secrets::parse("github_token='configured-secret'", 0o600)?,
            Some(started.history.clone()),
        );
        let config = Config::from_toml_str("[log]\ncall_output_bytes=4096")?;
        layer.configure_calls(*config.log());
        let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

        let git = Git::new(
            AbsolutePath::from_str(repo.to_str().ok_or("a UTF-8 path")?)?,
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        );
        let round = RoundId::from_str("round-20261203-120000-a1a1")?;
        let task = TaskId::from_str("task-20261203-120000-a1a1")?;
        let outcome = git
            .bring_over(&worker, &round, &task)
            .with_subscriber(dispatch.clone())
            .await?;
        assert!(
            matches!(outcome, BringOver::Applied { .. }),
            "the commit applies: {outcome:?}"
        );

        started.history.flush();
        let db = rusqlite::Connection::open(history_dir.path().join("history.db"))?;
        let mut statement = db.prepare(
            "SELECT operation, outcome, code, stdout, stderr FROM outside_calls WHERE args LIKE '%--index-info%'",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            rows,
            vec![(
                "update-index".to_owned(),
                "ok".to_owned(),
                Some(0),
                String::new(),
                String::new(),
            )]
        );
        started.writer.close()?;
        Ok(())
    }
}
