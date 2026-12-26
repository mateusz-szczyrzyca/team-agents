//! What the run engine records of how the calls of each CLI ended: every ended call has a result step that names the
//! step of its call. Against the recorded streams of the four CLIs, replayed by `tests/fixtures/run/fake-recorded.sh`,
//! with a real history database.

#[cfg(test)]
mod run_history_results {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::cli::{ActivityEvent, CallOutcome, McpServerKind, RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
    use agent_core::ids::{BranchName, Clock, RunId, TaskId, TeamId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::Timestamp;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::history::{History, HistoryDb, Reader, Setup, TracingReporter};
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// The time of the clock of every test.
    const NOW: &str = "2026-11-12T10:00:00Z";

    /// A session ID.
    const SESSION: &str = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07";

    struct FixedClock(UtcDateTime);

    impl Clock for FixedClock {
        fn now(&self) -> UtcDateTime {
            self.0
        }
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn now() -> Timestamp {
        Timestamp::from_str(NOW).unwrap()
    }

    /// Runs real git for the setup of a test.
    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The name of the key of `[binaries]` and the value of `cli` that make the engine start the stand-in as `cli`.
    fn cli_name(cli: CliKind) -> (&'static str, &'static str) {
        match cli {
            CliKind::Claude => ("claude", "claude"),
            CliKind::Codex => ("codex", "codex"),
            CliKind::Gemini => ("gemini", "agy"),
            CliKind::Opencode => ("opencode", "opencode"),
        }
    }

    /// The recorded steps of one run of `cli` that replayed `stream`.
    async fn steps_of(cli: CliKind, stream: &str) -> Vec<ActivityEvent> {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let (kind, binary_key) = cli_name(cli);
        let binary = format!("{}/tests/fixtures/run/fake-recorded.sh", env!("CARGO_MANIFEST_DIR"));
        let config = Config::from_toml_str(&format!(
            "[agents.agent-1]\ncli = \"{kind}\"\n[tiers]\nnormal = [\"agent-1\"]\n[binaries]\n{binary_key} = \"{binary}\"\n"
        ))
        .unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
        let started = History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(1024).unwrap(),
            },
        )
        .unwrap();
        let history = started.history.clone();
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
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/opt/bin")),
        })
        .with_history(history.clone());
        let worktree = tempfile::tempdir().unwrap();
        git(worktree.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(worktree.path().join("README.md"), "hello\n").unwrap();
        git(worktree.path(), &["add", "README.md"]);
        git(worktree.path(), &["commit", "-q", "-m", "first"]);
        std::fs::write(worktree.path().join(".git/info/exclude"), ".fake-*\n").unwrap();
        std::fs::write(worktree.path().join(".fake-scenario"), stream).unwrap();
        let run = RunId::from_str("run-20261112-100001-r1r1").unwrap();
        let task = TaskId::from_str("task-20261112-100000-t1t1").unwrap();
        history.record(Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: TeamId::from_str("team-20261112-100000-t0t0").unwrap(),
            task: task.clone(),
            at: now(),
            agent: AgentIdentity {
                name: "agent-1".to_owned(),
                tier: Tier::Normal,
                cli,
                model: None,
            },
            role: Role::Solo,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: "Do the item.".to_owned(),
            worktree: abs(worktree.path()),
            branch: BranchName::from_str("main").unwrap(),
            session: None,
        })));
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task,
            run: run.clone(),
            cli,
            model: None,
            extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
            mode: RunMode::New {
                session_id: SessionId::from_str(SESSION).unwrap(),
            },
            prompt: "Do the item.".to_owned(),
            working_dir: abs(worktree.path()),
            identity: CommitIdentity::new("agent-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
            mcp_servers: BTreeMap::<McpServerKind, agent_core::config::CommandLine>::new(),
            context: None,
            output: None,
        };
        let verdict = engine.run(job, &CancellationToken::new()).await.unwrap();
        let RunVerdict::Finished(_) = verdict else {
            panic!("{verdict:?}")
        };
        history.flush();
        let steps = Reader::open(&home.history_file()).unwrap().steps(&run).unwrap();
        steps.into_iter().map(|step| step.value.event).collect()
    }

    /// The results among `events`, as the number of the step each names and how it ended.
    fn results(events: &[ActivityEvent]) -> Vec<(u32, CallOutcome, Option<i64>)> {
        events
            .iter()
            .filter_map(|event| match event {
                ActivityEvent::Ended { call, result, .. } => Some((call.get(), result.outcome, result.exit_code)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_codex_run_records_the_exit_code_of_its_command_and_the_end_of_its_tool_calls() {
        let events = steps_of(CliKind::Codex, "codex/done.jsonl").await;

        let found = results(&events);

        assert_eq!(
            found.iter().filter(|(_, _, code)| *code == Some(0)).count(),
            1,
            "{found:?}"
        );
        assert_eq!(found.len(), 9, "{found:?}");
        assert!(
            found.iter().all(|(_, outcome, _)| *outcome == CallOutcome::Ok),
            "{found:?}"
        );
    }

    #[tokio::test]
    async fn an_opencode_run_records_the_end_of_its_tool_calls_with_no_exit_code() {
        let events = steps_of(CliKind::Opencode, "opencode/tools.jsonl").await;

        let found = results(&events);

        assert_eq!(found.len(), 6, "{found:?}");
        assert!(found.iter().all(|(_, _, code)| code.is_none()), "{found:?}");
    }

    #[tokio::test]
    async fn an_antigravity_run_records_the_start_of_a_call_when_it_is_active_and_its_end_when_it_is_done() {
        let events = steps_of(CliKind::Gemini, "agy/done.jsonl").await;

        let found = results(&events);

        assert_eq!(found.len(), 5, "{found:?}");
        assert!(
            found
                .iter()
                .all(|(_, outcome, code)| *outcome == CallOutcome::Ok && code.is_none()),
            "{found:?}"
        );
    }
}
