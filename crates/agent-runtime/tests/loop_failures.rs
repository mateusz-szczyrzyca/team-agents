//! The engine's repeated-failure stop against a stand-in for the `claude` CLI (`tests/fixtures/run/fake-loop-claude.sh`):
//! one failing call repeated reaches `[watchdog] loop_failures` and ends the run as hung, while failures with successes
//! in between leave it running to its own end.

#[cfg(test)]
mod activity_support;

#[cfg(test)]
mod loop_failures {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use agent_core::cli::{ActivityEvent, RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::decide::outcome::StoppedBy;
    use agent_core::ids::{Clock, RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_core::state::{RunEnd, Timestamp};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, FinishedRun, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// The time of the clock of every test.
    const NOW: &str = "2026-11-12T10:00:00Z";

    const SESSION: &str = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07";

    /// How long a test waits for a run the repeated-failure stop should end at once.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// The hang limit of these tests: long enough that only the repeated-failure stop can end the run.
    const LONG_HANG: Duration = Duration::from_secs(60);

    struct FixedClock(UtcDateTime);

    impl Clock for FixedClock {
        fn now(&self) -> UtcDateTime {
            self.0
        }
    }

    fn fake_cli() -> String {
        format!("{}/tests/fixtures/run/fake-loop-claude.sh", env!("CARGO_MANIFEST_DIR"))
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn now() -> Timestamp {
        Timestamp::from_str(NOW).unwrap()
    }

    struct Env {
        home: Home,
        _home_dir: tempfile::TempDir,
        worktree: tempfile::TempDir,
        engine: RunEngine,
        task: TaskId,
    }

    async fn env() -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n[watchdog]\nloop_failures = 3\nhang_minutes = 30\n",
            fake_cli(),
        ))
        .unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::parse("", 0o600).unwrap()),
            supervisor: Supervisor::new(NonZeroUsize::new(4).unwrap()),
            clock: SharedClock::new(FixedClock(now().as_utc())),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: LONG_HANG,
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/usr/local/bin")),
        });
        Env {
            home,
            _home_dir: home_dir,
            worktree: tempfile::tempdir().unwrap(),
            engine,
            task: TaskId::from_str("task-20261112-100000-t1t1").unwrap(),
        }
    }

    impl Env {
        fn job(&self, scenario: &str) -> RunJob {
            std::fs::write(self.worktree.path().join(".fake-scenario"), scenario).unwrap();
            RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: self.task.clone(),
                run: RunId::from_str("run-20261112-100001-r1r1").unwrap(),
                cli: CliKind::Claude,
                model: None,
                extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
                mode: RunMode::New {
                    session_id: SessionId::from_str(SESSION).unwrap(),
                },
                prompt: "Do the item.".to_owned(),
                working_dir: abs(self.worktree.path()),
                identity: CommitIdentity::new("claude-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
                mcp_servers: BTreeMap::new(),
                context: None,
                output: None,
            }
        }
    }

    /// A subscriber that captures the fallback log lines of a run, for checking the `run_hung` fields.
    fn logging_dispatch() -> (Arc<Mutex<Vec<String>>>, tracing::Dispatch) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&lines);
        let layer = agent_runtime::history::HistoryLayer::deferred(
            agent_core::log::LogLevel::Debug,
            SharedClock::new(FixedClock(now().as_utc())),
            Secrets::default(),
        );
        layer.with_stderr_sink(Arc::new(move |line: &str| {
            captured.lock().unwrap().push(line.to_owned());
        }));
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(tracing_subscriber::registry(), layer);
        (lines, tracing::Dispatch::new(subscriber))
    }

    /// The steps of the task's run recorded in its history.
    fn recorded_steps(env: &Env, writer: agent_runtime::history::Writer) -> Vec<ActivityEvent> {
        writer.close().unwrap();
        agent_runtime::history::Reader::open(&env.home.history_file())
            .unwrap()
            .steps_of_task(&env.task)
            .unwrap()
            .into_iter()
            .map(|row| row.value.event)
            .collect()
    }

    fn finished(verdict: RunVerdict) -> FinishedRun {
        match verdict {
            RunVerdict::Finished(run) => *run,
            other @ RunVerdict::Interrupted { .. } => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_run_that_repeats_one_failing_call_is_stopped_as_hung() {
        let mut env = env().await;
        let job = env.job("repeat-failures");
        let run = job.run.clone();
        let recorded = super::activity_support::start(&env.home, env.task.clone(), run.clone());
        env.engine = env.engine.with_history(recorded.history);
        let (lines, dispatch) = logging_dispatch();

        let verdict = tokio::time::timeout(
            PATIENCE,
            tracing::instrument::WithSubscriber::with_subscriber(
                env.engine.run(job, &CancellationToken::new()),
                dispatch,
            ),
        )
        .await
        .expect("the repeated-failure stop must end the run before the hang limit")
        .unwrap();
        let finished = finished(verdict);

        assert_eq!(finished.classified.end, RunEnd::Hung);
        assert_eq!(finished.finish.stopped_by, StoppedBy::Watchdog);

        let steps = recorded_steps(&env, recorded.writer);
        let stopped: Vec<&str> = steps
            .iter()
            .filter_map(|event| match event {
                ActivityEvent::Info(text) if text.starts_with("stopped:") => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(stopped.len(), 1, "{steps:?}");
        assert!(
            stopped[0].starts_with("stopped: the call \"command: false\" failed "),
            "{stopped:?}"
        );
        assert!(stopped[0].ends_with(" times in a row"), "{stopped:?}");

        let logged = lines
            .lock()
            .unwrap()
            .iter()
            .find(|line| line.contains("event=run_hung") && line.contains("\"cause\":\"repeated_failure\""))
            .cloned()
            .expect("the run_hung log with cause repeated_failure");
        assert!(logged.contains(&format!("task={}", env.task)), "{logged}");
        assert!(logged.contains(&format!("run={run}")), "{logged}");
        assert!(logged.contains("\"label\":\"command: false\""), "{logged}");
        assert!(logged.contains("\"failures\":"), "{logged}");
    }

    #[tokio::test]
    async fn a_failing_call_between_successes_is_not_stopped() {
        let mut env = env().await;
        let job = env.job("alternating");
        let run = job.run.clone();
        let recorded = super::activity_support::start(&env.home, env.task.clone(), run);
        env.engine = env.engine.with_history(recorded.history);

        let verdict = tokio::time::timeout(PATIENCE, env.engine.run(job, &CancellationToken::new()))
            .await
            .expect("the alternating run must end by itself")
            .unwrap();
        let finished = finished(verdict);

        assert_eq!(
            finished.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        );
        assert_eq!(finished.finish.stopped_by, StoppedBy::Nobody);
        let steps = recorded_steps(&env, recorded.writer);
        assert!(
            !steps
                .iter()
                .any(|event| matches!(event, ActivityEvent::Info(text) if text.starts_with("stopped:"))),
            "{steps:?}"
        );
    }
}
