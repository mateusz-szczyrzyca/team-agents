//! A configured secret that straddles the transport limit of a call's output is still redacted.
#[cfg(test)]
mod transport {
    use agent_core::{
        config::{AbsolutePath, Config, EnvName, Secrets},
        history::MaxTextBytes,
        ids::Clock,
        log::LogLevel,
        state::Timestamp,
    };
    use agent_runtime::{
        clock::SharedClock,
        git::{CommitIdentity, Git},
        history::{History, HistoryDb, HistoryLayer, Setup, Started, TracingReporter},
    };
    use std::{num::NonZeroUsize, path::Path, str::FromStr, sync::Arc};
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

    struct Rig {
        dir: tempfile::TempDir,
        started: Started,
        dispatch: tracing::Dispatch,
    }

    fn rig(bytes: u32, secrets: Secrets) -> Result<Rig, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let initialized = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .output()?;
        assert_eq!(initialized.status.code(), Some(0));
        let db = HistoryDb::open(&dir.path().join("history.db"), MaxTextBytes::default())?;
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
            secrets,
            Some(started.history.clone()),
        );
        let config = Config::from_toml_str(&format!("[log]\ncall_output_bytes={bytes}"))?;
        layer.configure_calls(*config.log());
        let dispatch = tracing_subscriber::registry().with(layer).into();
        Ok(Rig { dir, started, dispatch })
    }

    fn git(path: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(path.to_str().unwrap()).unwrap(),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        )
        .without_ambient_config()
    }

    fn scripted(rig: &Rig, output: &str) -> Result<Git, Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let bin = rig.dir.path().join("bin");
        std::fs::create_dir(&bin)?;
        let script = bin.join("git");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s' '{output}'\n"))?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        Ok(git(rig.dir.path()).with_env(EnvName::from_str("PATH")?, bin.to_str().unwrap()))
    }

    #[tokio::test]
    async fn secret_crossing_the_transport_limit_is_redacted() -> TestResult {
        // Each "x" line is one branch name: 65,532 bytes, then "x", so the secret starts at byte 65,533 and ends past
        // the 65,536-byte transport boundary.
        let filler = "x\n".repeat(32_766);
        let rig = rig(65_536, Secrets::parse("github_token='configured-secret'", 0o600)?)?;
        scripted(&rig, &format!("{filler}xconfigured-secret"))?
            .local_branches()
            .with_subscriber(rig.dispatch.clone())
            .await?;
        rig.started.history.flush();
        let db = rusqlite::Connection::open(rig.dir.path().join("history.db"))?;
        let stdout: String = db.query_row("SELECT stdout FROM outside_calls", [], |r| r.get(0))?;
        assert!(!stdout.contains("con"), "no prefix of the secret is stored");
        assert!(stdout.ends_with("[REDACTED]") || stdout.len() == 65_536);
        rig.started.writer.close()?;
        Ok(())
    }
}
