//! Outside-call recording through the public git and agentbus wrappers.
#[cfg(test)]
mod recording {
    use agent_core::{
        config::{AbsolutePath, Config, EnvName, Program, Secrets},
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
    use std::{
        num::NonZeroUsize,
        path::Path,
        str::FromStr,
        sync::{Arc, Mutex},
    };
    use tracing::{Instrument, instrument::WithSubscriber};
    use tracing_subscriber::layer::SubscriberExt;

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    const TASK: &str = "task-20261203-090000-ab12";
    const RUN: &str = "run-20261203-090001-ab12";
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
        stderr: Arc<Mutex<String>>,
    }
    fn rig(level: LogLevel, bytes: u32, secrets: Secrets) -> Result<Rig, Box<dyn std::error::Error>> {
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
        let layer = HistoryLayer::new(level, SharedClock::new(Fixed), secrets, Some(started.history.clone()));
        let config = Config::from_toml_str(&format!("[log]\ncall_output_bytes={bytes}"))?;
        layer.configure_calls(*config.log());
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&stderr);
        layer.with_stderr_sink(Arc::new(move |line| sink.lock().unwrap().push_str(line)));
        let dispatch = tracing_subscriber::registry().with(layer).into();
        Ok(Rig {
            dir,
            started,
            dispatch,
            stderr,
        })
    }
    fn git(path: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(path.to_str().unwrap()).unwrap(),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        )
        .without_ambient_config()
    }
    fn connection(rig: &Rig) -> rusqlite::Connection {
        rig.started.history.flush();
        let db = rusqlite::Connection::open(rig.dir.path().join("history.db")).unwrap();
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='outside_calls')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(exists, "outside_calls table exists");
        let count: i64 = db
            .query_row("SELECT count(*) FROM outside_calls", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1, "one row per outside call");
        db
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
    async fn git_call_is_recorded_at_info() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let initialized = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(rig.dir.path())
            .output()?;
        assert_eq!(initialized.status.code(), Some(0));
        let branches = async {
            git(rig.dir.path())
                .local_branches()
                .instrument(tracing::info_span!("run", task = TASK, run = RUN))
                .await
        }
        .with_subscriber(rig.dispatch.clone())
        .await?;
        assert_eq!(branches, Vec::new());
        let db = connection(&rig);
        let row = db.query_row(
            "SELECT tool, operation, args, dir, task, run, outcome, code FROM outside_calls",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i32>(7)?,
                ))
            },
        )?;
        assert_eq!(row.0, "git");
        assert_eq!(row.1, "for-each-ref");
        let args: Vec<String> = serde_json::from_str(&row.2)?;
        assert!(args.ends_with(&[
            "for-each-ref".into(),
            "--format=%(refname:short)".into(),
            "refs/heads/".into()
        ]));
        assert_eq!(
            (row.3, row.4, row.5, row.6, row.7),
            (
                rig.dir.path().to_str().unwrap().into(),
                TASK.into(),
                RUN.into(),
                "ok".into(),
                0
            )
        );
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn failed_git_call_keeps_its_stderr() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let result = git(rig.dir.path())
            .tree_blobs(&"0123456789abcdef0123456789abcdef01234567".parse()?)
            .with_subscriber(rig.dispatch.clone())
            .await;
        assert!(matches!(result, Err(agent_runtime::git::GitError::Failed { .. })));
        let row = connection(&rig).query_row("SELECT outcome, code, stderr FROM outside_calls", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?, r.get::<_, String>(2)?))
        })?;
        assert_eq!((row.0, row.1), ("failed".into(), 128));
        assert!(row.2.contains("fatal:"));
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn git_that_cannot_start_is_an_error_row() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let result = git(&rig.dir.path().join("missing"))
            .local_branches()
            .with_subscriber(rig.dispatch.clone())
            .await;
        assert!(matches!(result, Err(agent_runtime::git::GitError::Run { .. })));
        let row = connection(&rig).query_row("SELECT outcome, code FROM outside_calls", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<i32>>(1)?))
        })?;
        assert_eq!(row, ("error".into(), None));
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn output_is_cut_and_measured() -> TestResult {
        for bytes in [16, 0] {
            let rig = rig(LogLevel::Info, bytes, Secrets::default())?;
            let git = scripted(&rig, &"x".repeat(100))?;
            assert_eq!(
                git.local_branches().with_subscriber(rig.dispatch.clone()).await?.len(),
                1
            );
            let row = connection(&rig).query_row("SELECT stdout, stdout_bytes, args FROM outside_calls", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
            })?;
            assert_eq!((row.0, row.1), ("x".repeat(usize::try_from(bytes)?), 100));
            assert!(row.2.contains("for-each-ref"));
            rig.started.writer.close()?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn url_user_info_is_hidden() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let result = git(rig.dir.path())
            .resolve_commit("https://x-access-token:abc123@example.com/r.git")
            .with_subscriber(rig.dispatch.clone())
            .await?;
        assert_eq!(result, None);
        let args = connection(&rig).query_row("SELECT args FROM outside_calls", [], |r| r.get::<_, String>(0))?;
        assert!(args.contains("https://***@example.com/r.git"));
        assert!(!args.contains("abc123"));
        let text = connection(&rig).query_row(
            "SELECT operation || args || coalesce(dir,'') || coalesce(team,'') || coalesce(task,'') || coalesce(run,'') || stdout || stderr FROM outside_calls",
            [], |r| r.get::<_, String>(0),
        )?;
        assert!(!text.contains("abc123"));
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn url_user_info_with_apostrophe_is_hidden() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let result = git(rig.dir.path())
            .resolve_commit("https://user:sec'ret@example.com/r.git")
            .with_subscriber(rig.dispatch.clone())
            .await?;
        assert_eq!(result, None);
        let args = connection(&rig).query_row("SELECT args FROM outside_calls", [], |r| r.get::<_, String>(0))?;
        let args: Vec<String> = serde_json::from_str(&args)?;
        assert_eq!(args.last().unwrap(), "https://***@example.com/r.git^{commit}");
        let text = connection(&rig).query_row(
            "SELECT operation || args || coalesce(dir,'') || coalesce(team,'') || coalesce(task,'') || coalesce(run,'') || stdout || stderr FROM outside_calls",
            [], |r| r.get::<_, String>(0),
        )?;
        assert!(!text.contains("sec'ret"));
        rig.started.writer.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn url_user_info_is_hidden_in_both_outputs() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let bin = rig.dir.path().join("bin");
        std::fs::create_dir(&bin)?;
        let script = bin.join("git");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf %s \"https://user:sec'ret@example.com/out\"\nprintf %s \"https://user:sec'ret@example.com/err\" >&2\n",
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        git(rig.dir.path())
            .with_env(EnvName::from_str("PATH")?, bin.to_str().unwrap())
            .merge_abort()
            .with_subscriber(rig.dispatch.clone())
            .await?;
        let outputs = connection(&rig).query_row("SELECT stdout,stderr FROM outside_calls", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        assert_eq!(
            outputs,
            (
                "https://***@example.com/out".into(),
                "https://***@example.com/err".into()
            )
        );
        rig.started.writer.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn binary_call_outputs_keep_original_byte_prefixes() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        let rig = rig(LogLevel::Info, 1, Secrets::default())?;
        let bin = rig.dir.path().join("bin");
        std::fs::create_dir(&bin)?;
        let script = bin.join("git");
        std::fs::write(&script, "#!/bin/sh\nprintf '\\377AB'\nprintf '\\303\\251Z' >&2\n")?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        git(rig.dir.path())
            .with_env(EnvName::from_str("PATH")?, bin.to_str().unwrap())
            .merge_abort()
            .with_subscriber(rig.dispatch.clone())
            .await?;
        let outputs = connection(&rig).query_row(
            "SELECT stdout,stdout_bytes,stderr,stderr_bytes FROM outside_calls",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )?;
        assert_eq!(outputs, ("\u{fffd}".into(), 3, "\u{fffd}".into(), 3));
        rig.started.writer.close()?;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_git_keeps_partial_streams_and_lengths() -> TestResult {
        use agent_runtime::{
            git::{GitError, GitLimits},
            process::CaptureError,
        };
        use std::{os::unix::fs::PermissionsExt, time::Duration};
        for kept in [1024, 4] {
            let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
            let bin = rig.dir.path().join("bin");
            std::fs::create_dir(&bin)?;
            let script = bin.join("git");
            // Close both streams before announcing readiness: all output is already available to the reader.
            std::fs::write(
                &script,
                "#!/bin/sh\nprintf %s partial-output\nprintf %s partial-error >&2\nexec 1>&- 2>&-\n: > ready\nwhile :; do :; done\n",
            )?;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
            let git = git(rig.dir.path())
                .with_env(EnvName::from_str("PATH")?, bin.to_str().unwrap())
                .with_limits(GitLimits {
                    local_timeout: Duration::from_secs(120),
                    max_output_bytes: kept,
                    ..GitLimits::default()
                });
            let ready = rig.dir.path().join("ready");
            let clock = async {
                // Keep the paused runtime runnable until the external process has produced its evidence.
                while !ready.exists() {
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(Duration::from_secs(120)).await;
            };
            let (result, ()) = tokio::join!(git.local_branches().with_subscriber(rig.dispatch.clone()), clock);
            assert!(matches!(
                result,
                Err(GitError::Run {
                    source: CaptureError::Timeout { .. },
                    ..
                })
            ));
            let row = connection(&rig).query_row(
                "SELECT outcome,code,stdout,stdout_bytes,stderr,stderr_bytes FROM outside_calls",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i32>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )?;
            let out = if kept == 4 { "part" } else { "partial-output" };
            let err = if kept == 4 { "part" } else { "partial-error" };
            assert_eq!(row, ("error".into(), None, out.into(), 14, err.into(), 13));
            rig.started.writer.close()?;
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_agentbus_keeps_partial_streams() -> TestResult {
        use agent_runtime::{
            agentbus::{AgentBus, AgentBusError},
            process::CaptureError,
        };
        use std::{os::unix::fs::PermissionsExt, time::Duration};
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let script = rig.dir.path().join("agentbus");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf %s partial-output\nprintf %s partial-error >&2\nexec 1>&- 2>&-\n: > \"$AGENTS_HOME/ready\"\nwhile :; do :; done\n",
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        let bus = AgentBus::new(
            Program::from_str(script.to_str().unwrap())?,
            AbsolutePath::from_str(rig.dir.path().to_str().unwrap())?,
        )
        .with_timeout(Duration::from_secs(120));
        let ready = rig.dir.path().join("ready");
        let clock = async {
            while !ready.exists() {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_secs(120)).await;
        };
        let (result, ()) = tokio::join!(bus.helper_list(false).with_subscriber(rig.dispatch.clone()), clock);
        assert!(matches!(
            result,
            Err(AgentBusError::Run {
                source: CaptureError::Timeout { .. },
                ..
            })
        ));
        let row = connection(&rig).query_row(
            "SELECT tool,outcome,code,stdout,stdout_bytes,stderr,stderr_bytes FROM outside_calls",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i32>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        )?;
        assert_eq!(
            row,
            (
                "agentbus".into(),
                "error".into(),
                None,
                "partial-output".into(),
                14,
                "partial-error".into(),
                13
            )
        );
        rig.started.writer.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn secret_is_redacted_in_output() -> TestResult {
        let rig = rig(
            LogLevel::Info,
            4096,
            Secrets::parse("github_token='configured-secret'", 0o600)?,
        )?;
        scripted(&rig, "configured-secret")?
            .local_branches()
            .with_subscriber(rig.dispatch.clone())
            .await?;
        let output = connection(&rig).query_row("SELECT stdout FROM outside_calls", [], |r| r.get::<_, String>(0))?;
        assert!(!output.contains("configured-secret"));
        assert_ne!(output, "");
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn agentbus_call_is_recorded() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        let binary = rig.dir.path().join("agentbus");
        let built = std::process::Command::new("go")
            .args(["build", "-o"])
            .arg(&binary)
            .arg(".")
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus"))
            .output()?;
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let bus = agent_runtime::agentbus::AgentBus::new(
            Program::from_str(binary.to_str().unwrap())?,
            AbsolutePath::from_str(rig.dir.path().to_str().unwrap())?,
        );
        assert_eq!(
            bus.helper_list(false).with_subscriber(rig.dispatch.clone()).await?,
            Vec::new()
        );
        let row = connection(&rig).query_row("SELECT tool, args FROM outside_calls", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        assert_eq!(row.0, "agentbus");
        let args: Vec<String> = serde_json::from_str(&row.1)?;
        assert_eq!(args.first().map(String::as_str), Some("helper-list"));
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn stderr_of_the_daemon_is_unchanged() -> TestResult {
        let rig = rig(LogLevel::Debug, 4096, Secrets::default())?;
        assert_eq!(
            scripted(&rig, "")?
                .local_branches()
                .with_subscriber(rig.dispatch.clone())
                .await?,
            Vec::new()
        );
        let output = rig.stderr.lock().unwrap().clone();
        assert!(output.contains("outside_call_completed"));
        assert!(!output.contains("outside_call_recorded"));
        assert!(!output.contains("stdout="));
        rig.started.writer.close()?;
        Ok(())
    }
    #[tokio::test]
    async fn daemon_logs_is_unchanged() -> TestResult {
        let rig = rig(LogLevel::Info, 4096, Secrets::default())?;
        assert_eq!(
            scripted(&rig, "")?
                .local_branches()
                .with_subscriber(rig.dispatch.clone())
                .await?,
            Vec::new()
        );
        assert_eq!(
            connection(&rig).query_row("SELECT count(*) FROM daemon_logs", [], |r| r.get::<_, i64>(0))?,
            0
        );
        rig.started.writer.close()?;
        Ok(())
    }
}
