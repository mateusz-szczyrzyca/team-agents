//! The run engine against a stand-in for the `claude` CLI (`tests/fixtures/run/fake-claude.sh`): every way a run can
//! end, the files and the environment it gets, its activity, the watchdog and the stop of a whole process group.

#[cfg(test)]
mod activity_support;

#[cfg(test)]
mod run_engine {
    mod control_tokens;
    mod github_access;
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use agent_core::cli::{McpServerKind, RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, CommandLine, Config, Language, Secrets};
    use agent_core::decide::outcome::{ExitStatus, PauseReason, StoppedBy};
    use agent_core::ids::{Clock, RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_core::state::{RunEnd, Timestamp};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{
        EngineParts, FinishedRun, MAX_PROMPT_ARGUMENT_BYTES, Progress, RunEngine, RunError, RunJob, RunTimings,
        RunVerdict,
    };
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// The time of the clock of every test.
    const NOW: &str = "2026-11-12T10:00:00Z";

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(20);

    const SESSION: &str = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07";

    struct FixedClock(UtcDateTime);

    impl Clock for FixedClock {
        fn now(&self) -> UtcDateTime {
            self.0
        }
    }

    fn fake_cli() -> String {
        format!("{}/tests/fixtures/run/fake-claude.sh", env!("CARGO_MANIFEST_DIR"))
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn now() -> Timestamp {
        Timestamp::from_str(NOW).unwrap()
    }

    fn after(span: time::Duration) -> Timestamp {
        Timestamp::from_utc(now().as_utc() + span).unwrap()
    }

    /// Whether the process is gone: not in the process table, or a zombie that only waits to be reaped.
    fn is_gone(pid: i32) -> bool {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return true;
        };
        text.rsplit_once(") ")
            .and_then(|(_, rest)| rest.chars().next())
            .is_none_or(|state| matches!(state, 'Z' | 'X'))
    }

    async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    struct Env {
        home: Home,
        _home_dir: tempfile::TempDir,
        worktree: tempfile::TempDir,
        engine: RunEngine,
        task: TaskId,
    }

    fn timings() -> RunTimings {
        RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(2),
            stop_grace: Duration::from_secs(5),
        }
    }

    async fn env_with(binary: &str, secrets: &str, timings: RunTimings) -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{binary}\"\n"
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
            secrets: Arc::new(Secrets::parse(secrets, 0o600).unwrap()),
            supervisor: Supervisor::new(NonZeroUsize::new(4).unwrap()),
            clock: SharedClock::new(FixedClock(now().as_utc())),
            local_offset: time::UtcOffset::UTC,
            timings,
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

    async fn env() -> Env {
        env_with(&fake_cli(), "", timings()).await
    }

    /// An environment whose agent `claude-1` runs the stand-in of opencode, `fake-opencode.sh`, with the default limits.
    async fn env_for_opencode_script() -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let binary = format!("{}/tests/fixtures/run/fake-opencode.sh", env!("CARGO_MANIFEST_DIR"));
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"opencode\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nopencode = \"{binary}\"\n"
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
            timings: timings(),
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

    /// An environment whose agent `claude-1` runs the stand-in of codex, `fake-codex.sh`, with the default limits.
    async fn env_for_codex_script() -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let binary = format!("{}/tests/fixtures/run/fake-codex.sh", env!("CARGO_MANIFEST_DIR"));
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"codex\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\ncodex = \"{binary}\"\n"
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
            timings: timings(),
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

    /// An environment whose agent `claude-1` runs the stand-in CLI as `opencode`, with its own configuration file.
    async fn env_for_opencode() -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let binary = fake_cli();
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"opencode\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nopencode = \"{binary}\"\n"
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
            timings: timings(),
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

    async fn env_with_paths(binary_dir: AbsolutePath, agent_path: &[AbsolutePath]) -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let path_list = agent_path
            .iter()
            .map(|p| format!("\"{}\"", p.as_path().display()))
            .collect::<Vec<_>>()
            .join(", ");
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\nagent_path = [{path_list}]\n",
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
            timings: timings(),
            agent_binary_dir: binary_dir,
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
        fn job(&self, scenario: &str, mode: RunMode) -> RunJob {
            std::fs::write(self.worktree.path().join(".fake-scenario"), scenario).unwrap();
            RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: self.task.clone(),
                run: RunId::from_str("run-20261112-100001-r1r1").unwrap(),
                cli: CliKind::Claude,
                model: None,
                extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
                mode,
                prompt: "Do the item.".to_owned(),
                working_dir: abs(self.worktree.path()),
                identity: CommitIdentity::new("claude-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
                mcp_servers: BTreeMap::new(),
                context: None,
                output: None,
            }
        }

        fn new_session() -> RunMode {
            RunMode::New {
                session_id: SessionId::from_str(SESSION).unwrap(),
            }
        }

        async fn finished(&self, scenario: &str) -> FinishedRun {
            let job = self.job(scenario, Self::new_session());
            match self.engine.run(job, &CancellationToken::new()).await.unwrap() {
                RunVerdict::Finished(run) => *run,
                other @ RunVerdict::Interrupted { .. } => panic!("{other:?}"),
            }
        }

        fn recorded(&self, name: &str) -> String {
            std::fs::read_to_string(self.worktree.path().join(name)).unwrap()
        }

        fn child(&self) -> i32 {
            self.recorded(".fake-child").trim().parse().unwrap()
        }
    }

    #[tokio::test]
    async fn a_run_that_reports_done_is_finished_with_its_session_and_final_message() {
        let env = env().await;

        let run = env.finished("done").await;

        assert_eq!(
            run.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        );
        assert_eq!(run.classified.pause, None);
        assert_eq!(run.finish.exit, ExitStatus::Code(0));
        assert_eq!(run.finish.stopped_by, StoppedBy::Nobody);
        assert_eq!(run.session, Some(SessionId::from_str(SESSION).unwrap()));
        assert_eq!(run.final_message.as_deref(), Some("Finished the item.\nSTATUS: DONE"));
        assert_eq!(run.progress, Progress::Made);
    }

    #[tokio::test]
    async fn a_run_that_called_a_tool_records_that_it_used_one() {
        let env = env().await;

        let run = env.finished("fail-tool").await;

        assert!(run.used_tool, "a run that streamed a tool call must record used_tool");
    }

    #[tokio::test]
    async fn a_run_that_only_spoke_does_not_record_a_tool_call() {
        let env = env().await;

        let run = env.finished("done").await;

        assert!(!run.used_tool, "a run with only text must not record used_tool");
    }

    #[tokio::test]
    async fn a_new_run_gives_the_cli_its_session_and_its_prompt() {
        let env = env().await;

        env.finished("done").await;

        let args = env.recorded(".fake-args");
        let args: Vec<&str> = args.lines().collect();
        assert!(
            args.windows(2).any(|pair| pair == ["--session-id", SESSION]),
            "{args:?}"
        );
        assert_eq!(args.last(), Some(&"Do the item."));
    }

    #[tokio::test]
    async fn a_resumed_run_names_the_session_it_resumes() {
        let env = env().await;
        let mode = RunMode::Resume {
            session_id: SessionId::from_str("ses-7").unwrap(),
        };

        let verdict = env
            .engine
            .run(env.job("done", mode), &CancellationToken::new())
            .await
            .unwrap();

        let RunVerdict::Finished(run) = verdict else {
            panic!("{verdict:?}")
        };
        assert_eq!(run.session, Some(SessionId::from_str("ses-7").unwrap()));
        let args = env.recorded(".fake-args");
        assert!(
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|pair| pair == ["--resume", "ses-7"])
        );
    }

    #[tokio::test]
    async fn the_activity_of_a_run_is_logged_in_the_task_directory_in_order() {
        let mut env = env().await;
        let run = "run-20261112-100001-r1r1".parse().unwrap();
        let recorded = super::activity_support::start(&env.home, env.task.clone(), run);
        env.engine = env.engine.with_history(recorded.history);
        env.finished("done").await;
        recorded.writer.close().unwrap();
        let events = agent_runtime::history::Reader::open(&env.home.history_file())
            .unwrap()
            .steps_of_task(&env.task)
            .unwrap();
        let kinds: Vec<_> = events
            .iter()
            .map(|row| agent_core::history::StepKind::of(&row.value.event))
            .collect();
        assert_eq!(
            kinds,
            [
                agent_core::history::StepKind::Info,
                agent_core::history::StepKind::Message,
                agent_core::history::StepKind::Info
            ]
        );
        assert_eq!(
            events[1].value.event,
            agent_core::cli::ActivityEvent::Text("working".to_owned())
        );
        assert_eq!(events[0].value.at.to_string(), NOW);
    }

    #[tokio::test]
    async fn the_output_of_a_run_is_kept_in_its_directory() {
        let env = env().await;
        let job = env.job("done", Env::new_session());
        let dir = env.home.run_dir(&job.task, &job.run);

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        assert!(
            std::fs::read_to_string(dir.join("out.jsonl"))
                .unwrap()
                .contains("STATUS: DONE")
        );
        assert!(dir.join("err.log").is_file());
        assert!(dir.join("mcp.json").is_file(), "the adapter's files are laid down");
        assert!(dir.join("claude-settings.json").is_file());
    }

    #[tokio::test]
    async fn the_end_of_a_run_without_a_status_line_is_no_status_with_its_exit_code() {
        // One run ID names one directory: each run gets its own home.
        let clean = env().await.finished("nostatus").await;
        let crashed = env().await.finished("crash").await;

        assert_eq!(clean.classified.end, RunEnd::NoStatus { exit_code: Some(0) });
        assert_eq!(crashed.classified.end, RunEnd::NoStatus { exit_code: Some(3) });
        assert_eq!(crashed.session, None);
        assert_eq!(crashed.progress, Progress::Nothing);
    }

    #[tokio::test]
    async fn a_failed_status_is_reported_as_it_is() {
        let env = env().await;

        let run = env.finished("fail").await;

        assert_eq!(
            run.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Failed
            }
        );
    }

    #[tokio::test]
    async fn an_exhausted_quota_pauses_the_task_until_the_reset_time_the_cli_gave() {
        let env = env().await;

        let run = env.finished("quota").await;

        let reset = after(time::Duration::hours(3));
        assert_eq!(run.classified.end, RunEnd::QuotaExhausted { resets_at: Some(reset) });
        let pause = run.classified.pause.unwrap();
        assert_eq!(pause.reason, PauseReason::Quota);
        assert_eq!(
            pause.until,
            after(time::Duration::hours(3) + time::Duration::minutes(1))
        );
        assert!(pause.evidence.contains("usage limit"), "{pause:?}");
    }

    #[tokio::test]
    async fn a_rate_limit_pauses_the_task_for_the_configured_minutes() {
        let env = env().await;

        let run = env.finished("ratelimit").await;

        assert_eq!(run.classified.end, RunEnd::RateLimited);
        let pause = run.classified.pause.unwrap();
        assert_eq!(pause.reason, PauseReason::RateLimit);
        assert_eq!(pause.until, after(time::Duration::minutes(6)));
    }

    #[tokio::test]
    async fn a_rejected_window_pauses_the_task_until_its_reset_and_tells_the_reset_in_local_time() {
        let env = env().await;

        let run = env.finished("rate-limit-window").await;

        assert_eq!(run.classified.end, RunEnd::RateLimited);
        let pause = run.classified.pause.unwrap();
        assert_eq!(pause.reason, PauseReason::RateLimit);
        assert_eq!(
            pause.until,
            after(time::Duration::hours(2) + time::Duration::minutes(1))
        );
        assert!(pause.evidence.starts_with("a quota: API Error: 429"), "{pause:?}");
        assert!(pause.evidence.ends_with(" · resets 2026-11-12 12:00:00"), "{pause:?}");
    }

    #[tokio::test]
    async fn a_deepinfra_refusal_pauses_the_task_and_its_evidence_names_the_status_message_and_code() {
        let env = env_for_opencode_script().await;
        let mut job = env.job("deepinfra-overload", Env::new_session());
        job.cli = CliKind::Opencode;
        job.model = Some("deepinfra/zai-org/GLM-5.3-Flash".parse().unwrap());

        let run = match env.engine.run(job, &CancellationToken::new()).await.unwrap() {
            RunVerdict::Finished(run) => *run,
            other @ RunVerdict::Interrupted { .. } => panic!("{other:?}"),
        };

        assert_eq!(run.classified.end, RunEnd::RateLimited);
        let pause = run.classified.pause.unwrap();
        assert_eq!(pause.reason, PauseReason::RateLimit);
        assert_eq!(pause.until, after(time::Duration::minutes(6)));
        assert_eq!(
            pause.evidence,
            "an overload: 429 · Model busy, retry later · engine_overloaded"
        );
    }

    #[tokio::test]
    async fn a_codex_capacity_refusal_keeps_its_structured_evidence() {
        let env = env_for_codex_script().await;
        let mut job = env.job("at-capacity", Env::new_session());
        job.cli = CliKind::Codex;
        let run = match env.engine.run(job, &CancellationToken::new()).await.unwrap() {
            RunVerdict::Finished(run) => *run,
            other @ RunVerdict::Interrupted { .. } => panic!("{other:?}"),
        };
        assert_eq!(run.classified.end, RunEnd::RateLimited);
        assert_eq!(
            run.classified.pause.as_ref().unwrap().kind,
            agent_core::decide::refusal::Kind::Overload
        );
        assert_eq!(
            run.classified.pause.unwrap().evidence,
            "an overload: Selected model is at capacity. Please try a different model."
        );
    }

    /// An environment whose agent `comp-1` runs the stand-in of codex with the account `comp-codex`, whose `CODEX_HOME`
    /// is `codex_home`.
    async fn env_for_codex_account(codex_home: &Path) -> Env {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let binary = format!("{}/tests/fixtures/run/fake-codex.sh", env!("CARGO_MANIFEST_DIR"));
        let config = Config::from_toml_str(&format!(
            "[accounts.comp-codex]\nowner = \"comp\"\n[accounts.comp-codex.env]\nCODEX_HOME = \"{}\"\n\
             [agents.comp-1]\ncli = \"codex\"\naccount = \"comp-codex\"\n[tiers]\nnormal = [\"comp-1\"]\n\
             [binaries]\ncodex = \"{binary}\"\n",
            codex_home.display()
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
            timings: timings(),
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

    #[tokio::test]
    async fn a_codex_run_leaves_the_readings_of_its_session_file() {
        // The stream of `done` names this thread as the session; the file is Codex's, in the day of the fixed clock.
        const THREAD: &str = "01a1aba7-2479-78e1-80a8-ac17afd18b33";
        const TOKEN_COUNT: &str = r#"{"timestamp":"2026-11-12T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"codex","limit_name":null,"primary":{"used_percent":95.0,"window_minutes":10080,"resets_at":1796040000},"secondary":null,"credits":null,"plan_type":"prolite"}}}"#;
        let codex_home = tempfile::tempdir().unwrap();
        let day = codex_home.path().join("sessions").join("2026").join("11").join("12");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-11-12T10-00-00-{THREAD}.jsonl")),
            TOKEN_COUNT,
        )
        .unwrap();
        let env = env_for_codex_account(codex_home.path()).await;
        let account = agent_core::config::AccountName::from_str("comp-codex").unwrap();
        let mut job = env.job("done", Env::new_session());
        job.cli = CliKind::Codex;

        let verdict = env
            .engine
            .run_held_as(
                job,
                Some(&account),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await
            .unwrap();

        assert!(matches!(verdict, RunVerdict::Finished(_)), "{verdict:?}");
        let readings = env.engine.take_readings();
        assert_eq!(readings.len(), 1);
        assert_eq!(
            readings[0].readings,
            vec![
                agent_core::limit_reading::LimitReading::from_unix(
                    agent_core::limit_reading::LimitWindow::SevenDay,
                    0.95,
                    1_796_040_000,
                )
                .unwrap()
            ]
        );
    }

    #[tokio::test]
    async fn a_resumed_codex_run_leaves_the_readings_of_the_session_it_resumes() {
        // The stream of `done` names THREAD, which is not the session the run resumes: the readings are those of RESUMED's file.
        const THREAD: &str = "01a1aba7-2479-78e1-80a8-ac17afd18b33";
        const RESUMED: &str = "ses-resumed-7";
        const TOKEN_COUNT: &str = r#"{"timestamp":"2026-11-12T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"codex","limit_name":null,"primary":{"used_percent":95.0,"window_minutes":10080,"resets_at":1796040000},"secondary":null,"credits":null,"plan_type":"prolite"}}}"#;
        let codex_home = tempfile::tempdir().unwrap();
        let day = codex_home.path().join("sessions").join("2026").join("11").join("12");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-11-12T10-00-00-{THREAD}.jsonl")),
            TOKEN_COUNT.replace("95.0", "10.0"),
        )
        .unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-11-12T10-00-00-{RESUMED}.jsonl")),
            TOKEN_COUNT,
        )
        .unwrap();
        let env = env_for_codex_account(codex_home.path()).await;
        let account = agent_core::config::AccountName::from_str("comp-codex").unwrap();
        let mut job = env.job(
            "done",
            RunMode::Resume {
                session_id: SessionId::from_str(RESUMED).unwrap(),
            },
        );
        job.cli = CliKind::Codex;

        let verdict = env
            .engine
            .run_held_as(
                job,
                Some(&account),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await
            .unwrap();

        assert!(matches!(verdict, RunVerdict::Finished(_)), "{verdict:?}");
        let readings = env.engine.take_readings();
        assert_eq!(readings.len(), 1);
        assert_eq!(
            readings[0].readings,
            vec![
                agent_core::limit_reading::LimitReading::from_unix(
                    agent_core::limit_reading::LimitWindow::SevenDay,
                    0.95,
                    1_796_040_000,
                )
                .unwrap()
            ]
        );
    }

    #[tokio::test]
    async fn a_claude_rejected_window_keeps_the_complete_result_evidence() {
        let env = env().await;
        let run = env.finished("rejected-window-fixture").await;
        assert_eq!(run.classified.end, RunEnd::RateLimited);
        assert_eq!(
            run.classified.pause.as_ref().unwrap().kind,
            agent_core::decide::refusal::Kind::Quota
        );
        assert_eq!(
            run.classified.pause.unwrap().evidence,
            "a quota: 429 · API Error: 429 rate limit exceeded · resets 3pm · resets 2026-11-12 12:00:00"
        );
    }

    #[tokio::test]
    async fn a_line_of_output_that_is_not_json_does_not_fail_the_run() {
        let env = env().await;

        let run = env.finished("garbage").await;

        assert_eq!(
            run.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        );
    }

    #[tokio::test]
    async fn the_status_after_more_output_than_one_look_reads_is_still_seen() {
        // No look at the output before the CLI ends: the end reads all of its 18 MB at once.
        let slow = RunTimings {
            poll: Duration::from_mins(10),
            hang: Duration::from_mins(20),
            stop_grace: Duration::from_secs(5),
        };
        let env = env_with(&fake_cli(), "", slow).await;

        let run = env.finished("flood").await;

        assert_eq!(
            run.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        );
        assert_eq!(run.final_message.as_deref(), Some("Finished the item.\nSTATUS: DONE"));
    }

    #[tokio::test]
    async fn a_silent_run_is_killed_by_the_watchdog_with_everything_it_started() {
        let env = env().await;

        let run = env.finished("hang").await;

        assert_eq!(run.classified.end, RunEnd::Hung);
        assert_eq!(run.classified.pause, None);
        assert_eq!(run.finish.stopped_by, StoppedBy::Watchdog);
        assert_eq!(run.finish.exit, ExitStatus::Signal);
        assert_eq!(
            run.session,
            Some(SessionId::from_str(SESSION).unwrap()),
            "the session is kept for the resume"
        );
        // The signal is delivered a moment after it is sent.
        let child = env.child();
        eventually("the child of the run to be gone", || is_gone(child)).await;
    }

    #[tokio::test]
    async fn a_run_that_ends_by_itself_leaves_no_process_it_started() {
        let env = env().await;

        let run = env.finished("done-child").await;

        assert_eq!(
            run.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        );
        assert_eq!(run.finish.stopped_by, StoppedBy::Nobody);
        // The signal is delivered a moment after it is sent.
        let child = env.child();
        eventually("the child of the run to be gone", || is_gone(child)).await;
    }

    #[tokio::test]
    async fn a_cancelled_run_is_stopped_whole_and_keeps_its_session() {
        let env = env().await;
        let cancel = CancellationToken::new();
        let job = env.job("hang", Env::new_session());
        let marker = env.worktree.path().join(".fake-child");

        let engine = env.engine.clone();
        let token = cancel.clone();
        let running = tokio::spawn(async move { engine.run(job, &token).await });
        eventually("the child of the run", || marker.is_file()).await;
        cancel.cancel();
        let verdict = running.await.unwrap().unwrap();

        assert_eq!(
            verdict,
            RunVerdict::Interrupted {
                session: Some(SessionId::from_str(SESSION).unwrap())
            }
        );
        // The signal is delivered a moment after it is sent.
        let child = env.child();
        eventually("the child of the run to be gone", || is_gone(child)).await;
    }

    #[tokio::test]
    async fn a_program_that_does_not_exist_is_a_spawn_error() {
        let env = env_with("/nonexistent/claude", "", timings()).await;

        let error = env
            .engine
            .run(env.job("done", Env::new_session()), &CancellationToken::new())
            .await
            .unwrap_err();

        assert!(
            matches!(
                &error,
                RunError::Spawn {
                    cli: CliKind::Claude,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    fn logging_dispatch() -> (Arc<std::sync::Mutex<Vec<String>>>, tracing::Dispatch) {
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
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

    fn model_call(lines: &Arc<std::sync::Mutex<Vec<String>>>) -> String {
        lines
            .lock()
            .unwrap()
            .iter()
            .find(|line| line.contains("event=outside_call_completed") && line.contains("\"tool\":\"claude\""))
            .cloned()
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn model_cli_completion_is_logged_for_exit_spawn_failure_and_cancellation() {
        let normal = env().await;
        let (normal_lines, normal_dispatch) = logging_dispatch();
        let normal_job = normal.job("done", Env::new_session());
        let normal_task = normal_job.task.clone();
        let normal_run = normal_job.run.clone();
        let normal_span = tracing::info_span!("test_run", task = %normal_task, run = %normal_run);
        let normal_result = tracing::instrument::WithSubscriber::with_subscriber(
            tracing::Instrument::instrument(normal.engine.run(normal_job, &CancellationToken::new()), normal_span),
            normal_dispatch,
        )
        .await;
        assert!(
            matches!(normal_result, Ok(RunVerdict::Finished(_))),
            "{normal_result:?}"
        );

        let missing = env_with("/nonexistent/claude", "", timings()).await;
        let (missing_lines, missing_dispatch) = logging_dispatch();
        let missing_result = tracing::instrument::WithSubscriber::with_subscriber(
            missing
                .engine
                .run(missing.job("done", Env::new_session()), &CancellationToken::new()),
            missing_dispatch,
        )
        .await;
        assert!(
            matches!(missing_result, Err(RunError::Spawn { .. })),
            "{missing_result:?}"
        );

        let cancelled = env().await;
        let (cancelled_lines, cancelled_dispatch) = logging_dispatch();
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let engine = cancelled.engine.clone();
        let job = cancelled.job("hang", Env::new_session());
        let marker = cancelled.worktree.path().join(".fake-child");
        let running = tokio::spawn(async move {
            tracing::instrument::WithSubscriber::with_subscriber(engine.run(job, &token), cancelled_dispatch).await
        });
        eventually("the fake CLI child", || marker.is_file()).await;
        cancel.cancel();
        let cancelled_result = running.await.unwrap();
        assert!(
            matches!(cancelled_result, Ok(RunVerdict::Interrupted { .. })),
            "{cancelled_result:?}"
        );

        let normal_call = model_call(&normal_lines);
        assert!(normal_call.contains("\"operation\":\"run\""), "{normal_call}");
        assert!(normal_call.contains("\"duration_ms\":"), "{normal_call}");
        assert!(normal_call.contains("\"exit_code\":0"), "{normal_call}");
        assert!(normal_call.contains("\"outcome\":\"ok\""), "{normal_call}");
        assert!(normal_call.contains(&format!("task={normal_task}")), "{normal_call}");
        assert!(normal_call.contains(&format!("run={normal_run}")), "{normal_call}");

        let missing_call = model_call(&missing_lines);
        assert!(missing_call.contains("\"outcome\":\"error\""), "{missing_call}");
        assert!(!missing_call.contains("\"exit_code\""), "{missing_call}");

        let cancelled_call = model_call(&cancelled_lines);
        assert!(cancelled_call.contains("\"outcome\":\"cancelled\""), "{cancelled_call}");
        assert!(!cancelled_call.contains("\"exit_code\""), "{cancelled_call}");
    }

    #[tokio::test]
    async fn successful_classification_logs_one_decision_but_cancellation_logs_none() {
        let normal = env().await;
        let (normal_lines, normal_dispatch) = logging_dispatch();
        let normal_result = tracing::instrument::WithSubscriber::with_subscriber(
            normal
                .engine
                .run(normal.job("done", Env::new_session()), &CancellationToken::new()),
            normal_dispatch,
        )
        .await;
        assert!(
            matches!(normal_result, Ok(RunVerdict::Finished(_))),
            "{normal_result:?}"
        );
        let decisions = |lines: &Arc<std::sync::Mutex<Vec<String>>>| {
            lines
                .lock()
                .unwrap()
                .iter()
                .filter(|line| {
                    line.contains("event=decision_taken") && line.contains("\"decision\":\"classify_outcome\"")
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let recorded = decisions(&normal_lines);
        assert_eq!(recorded.len(), 1, "missing classify_outcome decision: {normal_lines:?}");
        assert!(recorded[0].contains("\"input\":"), "{recorded:?}");
        assert!(recorded[0].contains("\"result\":"), "{recorded:?}");
        assert!(
            recorded[0].contains("succeeded") && recorded[0].contains("reported"),
            "{recorded:?}"
        );
        assert!(
            !recorded[0].contains("final_message") && !recorded[0].contains("evidence"),
            "{recorded:?}"
        );

        let cancelled = env().await;
        let (cancelled_lines, cancelled_dispatch) = logging_dispatch();
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let engine = cancelled.engine.clone();
        let job = cancelled.job("hang", Env::new_session());
        let marker = cancelled.worktree.path().join(".fake-child");
        let running = tokio::spawn(async move {
            tracing::instrument::WithSubscriber::with_subscriber(engine.run(job, &token), cancelled_dispatch).await
        });
        eventually("the fake CLI child", || marker.is_file()).await;
        cancel.cancel();
        let cancelled_result = running.await.unwrap();
        assert!(
            matches!(cancelled_result, Ok(RunVerdict::Interrupted { .. })),
            "{cancelled_result:?}"
        );
        assert!(
            decisions(&cancelled_lines).is_empty(),
            "cancellation is not a classification decision"
        );
    }

    #[tokio::test]
    async fn a_missing_working_directory_is_a_spawn_error() {
        let env = env().await;
        let mut job = env.job("done", Env::new_session());
        job.working_dir = abs(&env.worktree.path().join("missing"));

        let error = env.engine.run(job, &CancellationToken::new()).await.unwrap_err();

        assert!(matches!(&error, RunError::Spawn { .. }), "{error:?}");
    }

    #[tokio::test]
    async fn the_secrets_and_the_path_of_the_agents_are_the_environment_of_the_run() {
        let env = env_with(&fake_cli(), "[agent_env]\nFAKE_SECRET = \"s3cret\"\n", timings()).await;

        env.finished("env").await;

        assert_eq!(
            env.recorded(".fake-env"),
            "PATH=/usr/local/bin:/usr/bin:/bin\nFAKE_SECRET=s3cret\n"
        );
    }

    // Rule: the commits an agent makes in its run are the agent's, not the human's whose configuration git reads.
    #[tokio::test]
    async fn the_git_of_a_run_commits_as_the_agent_and_does_not_sign_without_a_key() {
        let env = env().await;

        env.finished("env-git").await;

        // The format and the key are the machine's own: without signing nothing reads them.
        let recorded = env.recorded(".fake-git");
        assert_eq!(
            recorded.lines().take(3).collect::<Vec<_>>(),
            [
                "author=claude-1 (agent) <agents@example.com>",
                "committer=claude-1 (agent) <agents@example.com>",
                "gpgsign=false",
            ]
        );
    }

    // Rule: with a signing key the commits of a run are signed with it.
    #[tokio::test]
    async fn the_git_of_a_run_signs_with_the_key_of_the_identity() {
        let env = env().await;
        let mut job = env.job("env-git", Env::new_session());
        job.identity = CommitIdentity::new(
            "codex-1".to_owned(),
            "bot@example.com".to_owned(),
            Some(AbsolutePath::from_str("/keys/agents.pub").unwrap()),
        );

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        assert_eq!(
            env.recorded(".fake-git"),
            "author=codex-1 <bot@example.com>\ncommitter=codex-1 <bot@example.com>\n\
             gpgsign=true\nformat=ssh\nkey=/keys/agents.pub\n"
        );
    }

    #[tokio::test]
    async fn the_mcp_servers_of_the_job_are_in_the_run_configuration() {
        let env = env().await;
        let mut job = env.job("done", Env::new_session());
        job.mcp_servers.insert(
            McpServerKind::Agentbus,
            CommandLine::try_from(vec!["/opt/bin/agentbus".to_owned(), "serve".to_owned()]).unwrap(),
        );
        let mcp = env.home.run_dir(&job.task, &job.run).join("mcp.json");

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        let text = std::fs::read_to_string(mcp).unwrap();
        assert!(text.contains("/opt/bin/agentbus") && text.contains("serve"), "{text}");
    }

    #[tokio::test]
    async fn a_job_without_a_window_writes_no_limit_for_its_model() {
        let env = env_for_opencode().await;
        let mut job = env.job("done", Env::new_session());
        job.cli = CliKind::Opencode;
        job.model = Some("deepinfra/zai-org/GLM-5.3-Flash".parse().unwrap());
        let configuration = env.home.run_dir(&job.task, &job.run).join("opencode-config.json");

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(configuration).unwrap()).unwrap();
        assert_eq!(
            config["provider"]["deepinfra"]["models"]["zai-org/GLM-5.3-Flash"],
            serde_json::json!({ "name": "zai-org/GLM-5.3-Flash" })
        );
    }

    #[tokio::test]
    async fn the_window_of_the_job_reaches_the_configuration_of_an_opencode_run() {
        let env = env_for_opencode().await;
        let mut job = env.job("done", Env::new_session());
        job.cli = CliKind::Opencode;
        job.model = Some("deepinfra/zai-org/GLM-5.3-Flash".parse().unwrap());
        job.context = Some(202_752);
        let configuration = env.home.run_dir(&job.task, &job.run).join("opencode-config.json");

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(configuration).unwrap()).unwrap();
        assert_eq!(
            config["provider"]["deepinfra"]["models"]["zai-org/GLM-5.3-Flash"],
            serde_json::json!({
                "name": "zai-org/GLM-5.3-Flash",
                "limit": { "context": 202_752, "output": 0 }
            })
        );
    }

    #[tokio::test]
    async fn the_output_of_the_job_reaches_the_configuration_of_an_opencode_run_with_its_window() {
        let env = env_for_opencode().await;
        let mut job = env.job("done", Env::new_session());
        job.cli = CliKind::Opencode;
        job.model = Some("deepinfra/zai-org/GLM-5.3-Flash".parse().unwrap());
        job.context = Some(202_752);
        job.output = Some(16_384);
        let configuration = env.home.run_dir(&job.task, &job.run).join("opencode-config.json");

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(configuration).unwrap()).unwrap();
        assert_eq!(
            config["provider"]["deepinfra"]["models"]["zai-org/GLM-5.3-Flash"]["limit"],
            serde_json::json!({ "context": 202_752, "output": 16_384 })
        );
    }

    #[tokio::test]
    async fn a_command_line_of_an_opencode_run_names_no_window() {
        let env = env_for_opencode().await;
        let mut job = env.job("done", Env::new_session());
        job.cli = CliKind::Opencode;
        job.model = Some("deepinfra/zai-org/GLM-5.3-Flash".parse().unwrap());
        job.context = Some(202_752);

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        let args = env.recorded(".fake-args");
        assert_eq!(
            args.lines().take(7).map(str::to_owned).collect::<Vec<_>>(),
            [
                "run",
                "--standalone",
                "--format",
                "json",
                "--auto",
                "-m",
                "deepinfra/zai-org/GLM-5.3-Flash",
            ]
        );
        assert!(
            !args.contains("202752") && !args.contains("202_752"),
            "the window reached the command line: {args}"
        );
    }

    #[tokio::test]
    async fn a_prompt_too_long_for_a_command_line_is_given_as_a_file() {
        let env = env().await;
        let mut job = env.job("done", Env::new_session());
        job.prompt = "x".repeat(MAX_PROMPT_ARGUMENT_BYTES + 1);
        let file = env.home.run_dir(&job.task, &job.run).join("prompt.md");

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        assert_eq!(
            std::fs::read_to_string(&file).unwrap().len(),
            MAX_PROMPT_ARGUMENT_BYTES + 1
        );
        let args = env.recorded(".fake-args");
        assert!(args.contains(file.to_str().unwrap()), "{args}");
        assert!(
            !args.contains("xxxxxxxxxx"),
            "the prompt itself was given as an argument"
        );
    }

    #[tokio::test]
    async fn a_prompt_of_the_largest_size_for_a_command_line_is_still_an_argument() {
        let env = env().await;
        let mut job = env.job("done", Env::new_session());
        job.prompt = "y".repeat(MAX_PROMPT_ARGUMENT_BYTES);

        env.engine.run(job, &CancellationToken::new()).await.unwrap();

        let args = env.recorded(".fake-args");
        assert_eq!(args.lines().last().map(str::len), Some(MAX_PROMPT_ARGUMENT_BYTES));
    }

    #[tokio::test]
    async fn what_the_run_keeps_in_the_worktree_is_kept_out_of_git_once() {
        let env = env().await;
        let status = Command::new("git")
            .current_dir(env.worktree.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        let serena = CommandLine::try_from(
            [
                "serena",
                "start-mcp-server",
                "--project",
                env.worktree.path().to_str().unwrap(),
            ]
            .map(str::to_owned)
            .to_vec(),
        )
        .unwrap();
        let exclude: PathBuf = env.worktree.path().join(".git/info/exclude");

        for _ in 0..2 {
            let mut job = env.job("done", Env::new_session());
            job.mcp_servers.insert(McpServerKind::Serena, serena.clone());
            env.engine.run(job, &CancellationToken::new()).await.unwrap();
        }

        let text = std::fs::read_to_string(exclude).unwrap();
        assert_eq!(text.lines().filter(|line| *line == ".serena/").count(), 1, "{text}");
    }

    #[tokio::test]
    async fn a_worktree_that_is_no_repository_cannot_keep_its_files_out_of_git() {
        let env = env().await;
        let mut job = env.job("done", Env::new_session());
        job.mcp_servers.insert(
            McpServerKind::Serena,
            CommandLine::try_from(vec!["serena".to_owned(), "start-mcp-server".to_owned()]).unwrap(),
        );

        let error = env.engine.run(job, &CancellationToken::new()).await.unwrap_err();

        assert!(
            matches!(&error, RunError::Exclude { worktree, .. } if *worktree == env.worktree.path()),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_run_directory_that_cannot_be_made_is_an_error_naming_the_file() {
        let env = env().await;
        let job = env.job("done", Env::new_session());
        let task_dir = env.home.task_dir(&job.task);
        std::fs::create_dir_all(&task_dir).unwrap();
        // A file where the directory of the runs should be.
        std::fs::write(task_dir.join("runs"), "").unwrap();

        let error = env.engine.run(job, &CancellationToken::new()).await.unwrap_err();

        assert!(
            matches!(&error, RunError::LayDown { path, .. } if path.starts_with(&task_dir)),
            "{error:?}"
        );
    }

    #[test]
    fn the_timings_of_the_configuration_are_its_hang_limit_a_look_a_second_and_ten_seconds_of_grace() {
        let config = Config::from_toml_str("[watchdog]\nhang_minutes = 7\n").unwrap();

        let timings = RunTimings::from_config(config.watchdog());

        assert_eq!(
            timings,
            RunTimings {
                poll: Duration::from_secs(1),
                hang: Duration::from_mins(7),
                stop_grace: Duration::from_secs(10),
            }
        );
    }

    #[tokio::test]
    async fn the_path_of_a_run_starts_with_the_agent_binary_directory() {
        let binary_dir = abs(Path::new("/injected/agent/bin"));
        let env = env_with_paths(binary_dir.clone(), &[abs(Path::new("/usr/bin"))]).await;
        let job = env.job("env", Env::new_session());
        env.engine.run(job, &CancellationToken::new()).await.unwrap();
        let env_content = env.recorded(".fake-env");
        let path_line = env_content.lines().find(|l| l.starts_with("PATH=")).unwrap();
        assert_eq!(path_line, "PATH=/injected/agent/bin:/usr/bin");
    }

    #[tokio::test]
    async fn an_agent_path_naming_the_agent_binary_directory_has_it_once_in_a_run() {
        let binary_dir = abs(Path::new("/injected/agent/bin"));
        let env = env_with_paths(
            binary_dir.clone(),
            &[
                abs(Path::new("/opt/bin")),
                binary_dir.clone(),
                abs(Path::new("/usr/bin")),
            ],
        )
        .await;
        let job = env.job("env", Env::new_session());
        env.engine.run(job, &CancellationToken::new()).await.unwrap();
        let env_content = env.recorded(".fake-env");
        let path_line = env_content.lines().find(|l| l.starts_with("PATH=")).unwrap();
        assert_eq!(path_line, "PATH=/injected/agent/bin:/opt/bin:/usr/bin");
    }

    #[tokio::test]
    async fn with_the_fake_cli_an_agent_in_a_later_agent_path_dir_is_not_the_one_a_run_starts() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let later = temp.path().join("later");
        std::fs::create_dir(&primary).unwrap();
        std::fs::create_dir(&later).unwrap();

        let primary_agent = primary.join("agent");
        std::fs::write(&primary_agent, "#!/bin/sh\necho 'from primary'\n").unwrap();
        let mut perms = std::fs::metadata(&primary_agent).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&primary_agent, perms).unwrap();

        let later_agent = later.join("agent");
        std::fs::write(&later_agent, "#!/bin/sh\necho 'from later'\n").unwrap();
        let mut perms = std::fs::metadata(&later_agent).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&later_agent, perms).unwrap();

        let env = env_with_paths(
            abs(&primary),
            &[abs(&later), abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        )
        .await;
        let job = env.job("agent", Env::new_session());
        env.engine.run(job, &CancellationToken::new()).await.unwrap();
        let agent_output = env.recorded(".fake-agent");
        assert_eq!(agent_output.trim(), "from primary");
    }

    #[tokio::test]
    async fn session_prompts_are_saved_whole_only_when_a_new_session_starts() {
        let env = env().await;
        let path = env.home.task_dir(&env.task).join("session-prompt.md");
        for (mode, prompt, expected) in [
            (Env::new_session(), "First prompt: żółw", "First prompt: żółw"),
            (
                RunMode::Resume {
                    session_id: SESSION.parse().unwrap(),
                },
                "Later changes",
                "First prompt: żółw",
            ),
            (Env::new_session(), "Replacement session", "Replacement session"),
        ] {
            let mut job = env.job("done", mode);
            job.prompt = prompt.to_owned();
            let verdict = env.engine.run(job, &CancellationToken::new()).await.unwrap();
            assert!(matches!(verdict, RunVerdict::Finished(_)), "{verdict:?}");
            assert_eq!(
                std::fs::read_to_string(&path).map_err(|error| error.kind()),
                Ok(expected.to_owned())
            );
        }
    }

    #[tokio::test]
    async fn an_unwritable_session_prompt_fails_before_the_cli_starts() {
        let env = env().await;
        let job = env.job("done", Env::new_session());
        let path = env.home.task_dir(&env.task).join("session-prompt.md");
        std::fs::create_dir_all(&path).unwrap();
        let result = env.engine.run(job, &CancellationToken::new()).await;
        assert!(matches!(result, Err(RunError::LayDown { path: failed, .. }) if failed == path));
        assert!(!env.worktree.path().join(".fake-args").exists());
    }
}
