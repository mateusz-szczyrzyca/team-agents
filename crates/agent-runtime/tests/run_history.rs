//! What the run engine records in the history: how each process was started (the command line the CLI saw, the names —
//! never the values — of its environment), every step in order, and what the run changed in its worktree. Against the
//! stand-in for `claude` of `tests/fixtures/run/fake-claude.sh`, in a real git repository, with a real history database.

#[cfg(test)]
mod run_history {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::process::Command;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use agent_core::cli::{ActivityEvent, McpServerKind, RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, EnvName, Language, Secrets};
    use agent_core::decide::checks::{Change, FileChange, Lines};
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
    use agent_core::ids::{BranchName, Clock, RunId, TaskId, TeamId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::{CommitId, RunEnd, Timestamp};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::history::{History, HistoryDb, OpenError, Reader, Setup, Started, TracingReporter};
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, MAX_PROMPT_ARGUMENT_BYTES, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// The time of the clock of every test.
    const NOW: &str = "2026-11-12T10:00:00Z";

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(20);

    /// A session ID.
    const SESSION: &str = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07";

    /// The value of a secret that must never reach the history.
    const SECRET: &str = "marker-4f1b9c0e-secret-value";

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

    fn fake_cli() -> String {
        format!("{}/tests/fixtures/run/fake-claude.sh", env!("CARGO_MANIFEST_DIR"))
    }

    /// Runs real git for the setup of a test.
    fn git(dir: &Path, args: &[&str]) -> String {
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
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// Where a test's run works: a repository with one commit, or a directory that is none.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Tree {
        Repository,
        Plain,
    }

    struct Rig {
        _home_dir: tempfile::TempDir,
        home: Home,
        worktree: tempfile::TempDir,
        engine: RunEngine,
        history: History,
        started: Option<Started>,
        run: RunId,
        task: TaskId,
        team: TeamId,
    }

    /// The history a rig records in.
    enum Kind {
        /// A real database.
        Database,
        /// A database that could not be opened.
        Broken,
    }

    async fn rig(tree: Tree, kind: Kind) -> Rig {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n",
            fake_cli()
        ))
        .unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let secrets = format!("[agent_env]\nFAKE_SECRET = \"{SECRET}\"\n");
        let worktree = tempfile::tempdir().unwrap();
        if tree == Tree::Repository {
            git(worktree.path(), &["init", "-q", "-b", "main"]);
            std::fs::write(worktree.path().join("README.md"), "hello\n").unwrap();
            git(worktree.path(), &["add", "README.md"]);
            git(worktree.path(), &["commit", "-q", "-m", "first"]);
            let exclude = worktree.path().join(".git/info/exclude");
            std::fs::write(exclude, ".fake-*\n").unwrap();
        }
        let (history, started) = match kind {
            Kind::Database => {
                let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
                let started = History::start(
                    db,
                    Setup {
                        reporter: Arc::new(TracingReporter),
                        capacity: NonZeroUsize::new(1024).unwrap(),
                    },
                )
                .unwrap();
                (started.history.clone(), Some(started))
            }
            Kind::Broken => {
                let in_the_way = home.history_file();
                std::fs::create_dir(&in_the_way).unwrap();
                let error: OpenError = HistoryDb::open(&in_the_way, MaxTextBytes::default()).unwrap_err();
                (History::unavailable(&error, Arc::new(TracingReporter)), None)
            }
        };
        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::parse(&secrets, 0o600).unwrap()),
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
        Rig {
            _home_dir: home_dir,
            home,
            worktree,
            engine,
            history,
            started,
            run: RunId::from_str("run-20261112-100001-r1r1").unwrap(),
            task: TaskId::from_str("task-20261112-100000-t1t1").unwrap(),
            team: TeamId::from_str("team-20261112-100000-t0t0").unwrap(),
        }
    }

    impl Rig {
        /// The record the owner hands in when it starts the run: the engine's records hang on it.
        fn record_run_start(&self) {
            self.history.record(Record::Run(Box::new(RunStart {
                run: self.run.clone(),
                team: self.team.clone(),
                task: self.task.clone(),
                at: now(),
                agent: AgentIdentity {
                    name: "claude-1".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Claude,
                    model: None,
                },
                role: Role::Solo,
                rounds: Vec::new(),
                why: RunWhy::FirstRun,
                prompt: "Do the item.".to_owned(),
                worktree: abs(self.worktree.path()),
                branch: BranchName::from_str("main").unwrap(),
                session: None,
            })));
        }

        fn job(&self, scenario: &str, prompt: &str) -> RunJob {
            std::fs::write(self.worktree.path().join(".fake-scenario"), scenario).unwrap();
            RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: self.task.clone(),
                run: self.run.clone(),
                cli: CliKind::Claude,
                model: None,
                extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
                mode: RunMode::New {
                    session_id: SessionId::from_str(SESSION).unwrap(),
                },
                prompt: prompt.to_owned(),
                working_dir: abs(self.worktree.path()),
                identity: CommitIdentity::new("claude-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
                mcp_servers: BTreeMap::<McpServerKind, agent_core::config::CommandLine>::new(),
                context: None,
                output: None,
            }
        }

        /// Runs `scenario` to its end, with the run's start recorded first, and returns how it ended.
        async fn run(&self, scenario: &str, prompt: &str) -> RunEnd {
            self.record_run_start();
            let verdict = self
                .engine
                .run(self.job(scenario, prompt), &CancellationToken::new())
                .await
                .unwrap();
            let RunVerdict::Finished(finished) = verdict else {
                panic!("{verdict:?}")
            };
            finished.classified.end
        }

        fn reader(&self) -> Reader {
            self.history.flush();
            Reader::open(&self.home.history_file()).unwrap()
        }

        fn recorded(&self, name: &str) -> String {
            std::fs::read_to_string(self.worktree.path().join(name)).unwrap()
        }

        fn head(&self) -> CommitId {
            git(self.worktree.path(), &["rev-parse", "HEAD"]).parse().unwrap()
        }
    }

    fn done() -> RunEnd {
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        }
    }

    // Rule: the launch has the command line the CLI saw, the directory, the head, and the names of the environment.
    #[tokio::test]
    async fn the_launch_of_a_run_is_the_command_line_the_cli_saw_with_the_names_of_its_environment() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let head = rig.head();

        assert_eq!(rig.run("env", "Do the item.").await, done());

        let launch = rig.reader().run(&rig.run).unwrap().unwrap().launch.unwrap().value;
        assert_eq!(launch.program, fake_cli());
        assert_eq!(
            launch.args,
            rig.recorded(".fake-args")
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        );
        assert_eq!(launch.args.last().map(String::as_str), Some("Do the item."));
        assert_eq!(launch.working_dir, abs(rig.worktree.path()));
        assert_eq!(launch.head, Some(head));
        assert_eq!(launch.at, now());
        assert!(!launch.prompt_in_file);
        let names: Vec<&str> = launch.env_names.iter().map(EnvName::as_str).collect();
        assert_eq!(
            names,
            [
                "AGENTS_HOME",
                "CARGO_INCREMENTAL",
                "FAKE_SECRET",
                "GIT_AUTHOR_EMAIL",
                "GIT_AUTHOR_NAME",
                "GIT_COMMITTER_EMAIL",
                "GIT_COMMITTER_NAME",
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_KEY_0",
                "GIT_CONFIG_KEY_1",
                "GIT_CONFIG_VALUE_0",
                "GIT_CONFIG_VALUE_1",
                "PATH",
            ]
        );
    }

    // Rule: a prompt too long for a command line is recorded as sent through a file; the CLI saw the pointer.
    #[tokio::test]
    async fn a_prompt_too_long_for_the_command_line_is_recorded_as_sent_through_a_file() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let prompt = "x".repeat(MAX_PROMPT_ARGUMENT_BYTES + 1);

        rig.run("done", &prompt).await;

        let launch = rig.reader().run(&rig.run).unwrap().unwrap().launch.unwrap().value;
        assert!(launch.prompt_in_file);
        // The stand-in writes each argument and a line break; the pointer to the file has line breaks of its own.
        assert_eq!(format!("{}\n", launch.args.join("\n")), rig.recorded(".fake-args"));
        assert_ne!(launch.args.last(), Some(&prompt));
        assert!(launch.args.last().is_some_and(|last| last.contains("prompt.md")));
    }

    // Rule: no value of a secret is in the history, in the database or in its log.
    #[tokio::test]
    async fn the_value_of_a_secret_is_nowhere_in_the_files_of_the_history() {
        let rig = rig(Tree::Repository, Kind::Database).await;

        rig.run("env", "Do the item.").await;
        let launch = rig.reader().run(&rig.run).unwrap().unwrap().launch.unwrap().value;
        assert!(
            launch.env_names.iter().any(|name| name.as_str() == "FAKE_SECRET"),
            "the name is recorded"
        );
        rig.started.unwrap().writer.close().unwrap();

        let mut found = 0;
        for entry in std::fs::read_dir(rig.home.root()).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().unwrap().to_string_lossy().starts_with("history.db") {
                let bytes = std::fs::read(&path).unwrap();
                found += 1;
                assert!(
                    !bytes.windows(SECRET.len()).any(|window| window == SECRET.as_bytes()),
                    "{path:?}"
                );
            }
        }
        assert!(found >= 1);
    }

    // Rule: every step of the run is recorded, in order, numbered from 1, with its time: what the activity log shows.
    #[tokio::test]
    async fn the_steps_of_a_run_are_recorded_in_order_with_their_numbers_and_times() {
        let rig = rig(Tree::Repository, Kind::Database).await;

        rig.run("done", "Do the item.").await;

        let steps = rig.reader().steps(&rig.run).unwrap();
        let seen: Vec<(u32, ActivityEvent)> = steps
            .iter()
            .map(|step| (step.value.number.get(), step.value.event.clone()))
            .collect();
        assert_eq!(
            seen,
            [
                (1, ActivityEvent::Info("session started, model fake-model".to_owned())),
                (2, ActivityEvent::Text("working".to_owned())),
                (3, ActivityEvent::Info("result: success".to_owned())),
            ]
        );
        assert!(steps.iter().all(|step| step.value.at == now()));
    }

    // Rule: what the run committed and what it left in the tree are recorded from git.
    #[tokio::test]
    async fn the_end_of_every_call_is_a_step_with_its_call_and_a_call_that_never_ended_is_told_when_the_run_is_over() {
        let rig = rig(Tree::Repository, Kind::Database).await;

        rig.run("calls", "Do the item.").await;

        let steps = rig.reader().steps(&rig.run).unwrap();
        let seen: Vec<(u32, String)> = steps
            .iter()
            .map(|step| {
                (
                    step.value.number.get(),
                    agent_core::log::render::event::event_text(
                        &step.value.event,
                        agent_core::log::render::event::Detail::Brief,
                    ),
                )
            })
            .collect();
        let expected: Vec<(u32, String)> = [
            "info: session started, model fake-model",
            "command: echo hi",
            "tool call: Read /w/a.rs",
            "error: denied\\nby policy",
            "result: failed: denied — #3 tool call: Read /w/a.rs",
            "result: ok — #2 command: echo hi",
            "command: sleep 9",
            "tool call: tool call toolu_9, whose start the stream did not show",
            "result: ok — #8 tool call: tool call toolu_9, whose start the stream did not show",
            "info: result: success",
            "info: the call of step 7 never ended",
        ]
        .into_iter()
        .zip(1u32..)
        .map(|(text, number)| (number, text.to_owned()))
        .collect();
        assert_eq!(seen, expected);
    }

    #[tokio::test]
    async fn the_changes_of_a_run_are_its_commits_its_files_and_what_it_left_uncommitted() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let before = rig.head();

        rig.run("commit", "Do the item.").await;

        let changes = rig.reader().changes(&rig.run).unwrap().unwrap().value;
        let after = rig.head();
        assert_eq!(changes.head_before, Some(before));
        assert_eq!(changes.head_after, Some(after.clone()));
        assert_eq!(changes.commits.len(), 1);
        assert_eq!(changes.commits[0].id, after);
        assert_eq!(changes.commits[0].subject, "Work of the run");
        assert_eq!(
            changes.files,
            [FileChange {
                path: "work.txt".parse().unwrap(),
                change: Change::Added,
                lines: Lines::Text { added: 1, removed: 0 }
            }]
        );
        assert_eq!(
            changes.uncommitted,
            [FileChange {
                path: "left.txt".parse().unwrap(),
                change: Change::Added,
                lines: Lines::Text { added: 2, removed: 0 }
            }]
        );
    }

    // Rule: a run that is stopped is recorded as far as it got: the engine looks at the tree when the process is gone.
    #[tokio::test]
    async fn a_run_that_is_stopped_records_what_it_changed_before_it_was() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        rig.record_run_start();
        let cancel = CancellationToken::new();
        let job = rig.job("commit-busy", "Do the item.");
        let running = {
            let engine = rig.engine.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { engine.run(job, &cancel).await })
        };
        let left = rig.worktree.path().join("left.txt");
        let deadline = Instant::now() + PATIENCE;
        while !left.exists() {
            assert!(Instant::now() < deadline, "the run did not leave its file");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        cancel.cancel();
        let verdict = running.await.unwrap().unwrap();

        assert!(matches!(verdict, RunVerdict::Interrupted { .. }), "{verdict:?}");
        let changes = rig.reader().changes(&rig.run).unwrap().unwrap().value;
        assert_eq!(changes.commits.len(), 1);
        assert_eq!(changes.uncommitted.len(), 1);
    }

    // Rule: a worktree that is no repository has no heads and no changes, and the run is the same.
    #[tokio::test]
    async fn a_run_in_a_directory_that_is_no_repository_records_no_head_and_no_changes_and_ends_as_it_does() {
        let rig = rig(Tree::Plain, Kind::Database).await;

        assert_eq!(rig.run("done", "Do the item.").await, done());

        let reader = rig.reader();
        let row = reader.run(&rig.run).unwrap().unwrap();
        assert_eq!(row.launch.unwrap().value.head, None);
        assert_eq!(reader.changes(&rig.run).unwrap(), None);
        assert_eq!(reader.steps(&rig.run).unwrap().len(), 3);
    }

    // Rule: a history that cannot be written changes nothing about the run, and what it lost is counted.
    #[tokio::test]
    async fn a_history_that_cannot_be_written_does_not_change_how_a_run_ends_and_counts_what_it_lost() {
        let rig = rig(Tree::Repository, Kind::Broken).await;

        assert_eq!(rig.run("commit", "Do the item.").await, done());

        // The start of the run, its launch, its three steps and its changes.
        assert_eq!(rig.history.health().lost, 6);
        assert!(rig.recorded("work.txt").contains("the work"));
    }
    #[tokio::test]
    async fn echoing_the_session_supplied_to_the_cli_is_not_a_new_session() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        assert_eq!(rig.run("done", "Do the item.").await, done());
        let reader = rig.reader();
        assert_eq!(
            reader.sessions(&rig.run).unwrap(),
            Vec::<agent_core::history::RunSession>::new()
        );
    }
    #[tokio::test]
    async fn failed_head_and_change_capture_are_visible_as_losses_without_changing_the_run() {
        let rig = rig(Tree::Plain, Kind::Database).await;

        assert_eq!(rig.run("done", "Do the item.").await, done());

        assert_eq!(rig.history.health().lost, 2);
        assert_eq!(rig.reader().changes(&rig.run).unwrap(), None);
    }

    #[tokio::test]
    async fn unavailable_history_counts_the_skipped_capture_without_trying_the_invalid_repository() {
        let rig = rig(Tree::Plain, Kind::Broken).await;

        assert_eq!(rig.run("done", "Do the item.").await, done());

        // Start, launch, three steps and one skipped changes record. There is no extra head-capture failure.
        assert_eq!(rig.history.health().lost, 6);
    }

    #[tokio::test]
    async fn a_launch_whose_clock_cannot_stamp_it_is_counted_as_lost_while_the_run_finishes() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BadFirstClock(AtomicBool);

        impl Clock for BadFirstClock {
            fn now(&self) -> UtcDateTime {
                if self.0.swap(true, Ordering::SeqCst) {
                    now().as_utc()
                } else {
                    UtcDateTime::MIN
                }
            }
        }

        let mut rig = rig(Tree::Repository, Kind::Database).await;
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let config = Config::from_toml_str(&format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n",
            fake_cli()
        ))
        .unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        rig.engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::default()),
            supervisor: Supervisor::new(NonZeroUsize::new(4).unwrap()),
            clock: SharedClock::new(BadFirstClock(AtomicBool::new(false))),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/opt/bin")),
        })
        .with_history(rig.history.clone());

        assert_eq!(rig.run("done", "Do the item.").await, done());

        let reader = rig.reader();
        assert_eq!(reader.run(&rig.run).unwrap().unwrap().launch, None);
        assert_eq!(rig.history.health().lost, 1);
    }

    #[tokio::test]
    async fn failed_head_and_change_capture_write_round_linked_loss_notes_when_history_is_writable() {
        use agent_core::history::{
            HistoryEvent, ItemText, LostCause, LostKind, RecordKind, RoundOpening, RoundSubject, TeamStart,
        };
        use agent_core::ids::{ItemId, RoundId};
        use agent_core::state::MergeMode;

        let rig = rig(Tree::Plain, Kind::Database).await;
        let round: RoundId = "round-20261112-100000-r0r0".parse().unwrap();
        rig.history.record(Record::Team(Box::new(TeamStart {
            team: rig.team.clone(),
            at: now(),
            repo: "demo".to_owned(),
            base_branch: BranchName::from_str("main").unwrap(),
            merge: MergeMode::Autopilot,
            task_list: "# 1 — Feature\n## 1.1 — Item\nDo it.\n".to_owned(),
            plan: Vec::new(),
        })));
        rig.history.record(Record::Round(Box::new(RoundOpening {
            round: round.clone(),
            team: rig.team.clone(),
            at: now(),
            subject: RoundSubject::Item(ItemText {
                item: "1.1".parse::<ItemId>().unwrap(),
                title: "Item".to_owned(),
                description: "Do it.".to_owned(),
                expected_result: None,
                checks: None,
            }),
        })));
        rig.history.record(Record::Run(Box::new(RunStart {
            run: rig.run.clone(),
            team: rig.team.clone(),
            task: rig.task.clone(),
            at: now(),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round.clone()],
            why: RunWhy::FirstRun,
            prompt: "Do the item.".to_owned(),
            worktree: abs(rig.worktree.path()),
            branch: BranchName::from_str("main").unwrap(),
            session: None,
        })));

        let verdict = rig
            .engine
            .run(rig.job("done", "Do the item."), &CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(verdict, RunVerdict::Finished(_)));

        let records = rig.reader().round_records(&round).unwrap();
        let notes: Vec<_> = records
            .iter()
            .filter_map(|stored| match &stored.record {
                Record::Event(e) => match &e.event {
                    HistoryEvent::Lost {
                        what, cause, detail, ..
                    } => Some((*what, *cause, detail.as_str(), &stored.rounds)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(notes.len(), 2, "{records:?}");
        assert_eq!(
            (notes[0].0, notes[0].1),
            (LostKind::Record(RecordKind::Launch), LostCause::CaptureHead)
        );
        assert_ne!(notes[0].2, "");
        assert_eq!(notes[0].3, std::slice::from_ref(&round));
        assert_eq!(
            (notes[1].0, notes[1].1),
            (LostKind::Record(RecordKind::Changes), LostCause::CaptureChanges)
        );
        assert_ne!(notes[1].2, "");
        assert_eq!(notes[1].3, std::slice::from_ref(&round));
    }

    /// Starts and runs `scenario` as run `run` of the session, as the owner does for each run of a task.
    async fn run_of_session(rig: &Rig, run: &RunId, mode: RunMode, why: RunWhy, scenario: &str) -> RunEnd {
        rig.history.record(Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: rig.team.clone(),
            task: rig.task.clone(),
            at: now(),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: Vec::new(),
            why,
            prompt: "Do the item.".to_owned(),
            worktree: abs(rig.worktree.path()),
            branch: BranchName::from_str("main").unwrap(),
            session: None,
        })));
        std::fs::write(rig.worktree.path().join(".fake-scenario"), scenario).unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: rig.task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
            mode,
            prompt: "Do the item.".to_owned(),
            working_dir: abs(rig.worktree.path()),
            identity: CommitIdentity::new("claude-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
            mcp_servers: BTreeMap::<McpServerKind, agent_core::config::CommandLine>::new(),
            context: None,
            output: None,
        };
        let verdict = rig.engine.run(job, &CancellationToken::new()).await.unwrap();
        let RunVerdict::Finished(finished) = verdict else {
            panic!("{verdict:?}")
        };
        finished.classified.end
    }

    // Rule: three runs of one session record the context of each run as its CLI told it, growing with the session,
    // with the cost the CLI reported; each run's usage is read back from the history on its own.
    #[tokio::test]
    async fn three_runs_of_one_session_record_the_growing_context_of_each_run() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let session = SessionId::from_str(SESSION).unwrap();
        let runs = [
            RunId::from_str("run-20261112-100001-r1r1").unwrap(),
            RunId::from_str("run-20261112-100002-r2r2").unwrap(),
            RunId::from_str("run-20261112-100003-r3r3").unwrap(),
        ];
        let contexts = [42_000_u64, 200_000, 438_000];
        for (index, (run, context)) in runs.iter().zip(contexts).enumerate() {
            std::fs::write(rig.worktree.path().join(".fake-context"), context.to_string()).unwrap();
            let (mode, why) = if index == 0 {
                (
                    RunMode::New {
                        session_id: session.clone(),
                    },
                    RunWhy::FirstRun,
                )
            } else {
                (
                    RunMode::Resume {
                        session_id: session.clone(),
                    },
                    RunWhy::WakeUp,
                )
            };
            let end = run_of_session(&rig, run, mode, why, "context-from-file").await;
            assert_eq!(end, done());
        }
        let reader = rig.reader();
        for (run, context) in runs.iter().zip(contexts) {
            assert_eq!(
                reader.run_usage(run).unwrap(),
                Some(agent_core::cli::RunUsage {
                    first_context: Some(context),
                    last_context: Some(context),
                    tokens_written: Some(100),
                    cost_usd: Some(0.5),
                })
            );
        }
    }

    // Rule: the exit of the process of a run that reported a status is kept, whatever the status was: a run that said
    // DONE and exited with 3 is not told from one that exited with 0.
    #[tokio::test]
    async fn a_run_that_reported_done_and_exited_with_3_leaves_a_row_with_code_3() {
        let rig = rig(Tree::Repository, Kind::Database).await;

        assert_eq!(rig.run("done-exit-3", "Do the item.").await, done());

        assert_eq!(
            rig.reader()
                .run_exits(std::slice::from_ref(&rig.run))
                .unwrap()
                .remove(&rig.run),
            Some(agent_runtime::process::ExitReport::Exited { code: 3 })
        );
    }

    // Rule: a run that is cancelled has no exit to tell: the engine stopped its process, so no row is written.
    #[tokio::test]
    async fn a_run_that_is_cancelled_leaves_no_exit_row() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        rig.record_run_start();
        let cancel = CancellationToken::new();
        let job = rig.job("commit-busy", "Do the item.");
        let running = {
            let engine = rig.engine.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { engine.run(job, &cancel).await })
        };
        let left = rig.worktree.path().join("left.txt");
        let deadline = Instant::now() + PATIENCE;
        while !left.exists() {
            assert!(Instant::now() < deadline, "the run did not leave its file");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        cancel.cancel();
        let verdict = running.await.unwrap().unwrap();

        assert!(matches!(verdict, RunVerdict::Interrupted { .. }), "{verdict:?}");
        assert!(
            rig.reader()
                .run_exits(std::slice::from_ref(&rig.run))
                .unwrap()
                .is_empty()
        );
    }

    /// The bytes a subscriber writes, kept for a test to read.
    #[derive(Clone, Default)]
    struct Kept(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Kept {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    // Rule: a usage the history refuses is logged as a warning with its cause, and the run ends as it would have.
    #[tokio::test]
    async fn a_usage_the_history_refuses_is_logged_as_a_warning_with_its_cause_and_the_run_ends() {
        let mut rig = rig(Tree::Repository, Kind::Database).await;
        // The writer stops before the run: the usage of the run has no writer to go to.
        rig.started.take().unwrap().writer.close().unwrap();
        let kept = Kept::default();
        let logs = kept.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || logs.clone())
            .with_ansi(false)
            .finish();
        let run = RunId::from_str("run-20261112-100004-r4r4").unwrap();
        std::fs::write(rig.worktree.path().join(".fake-context"), "42000").unwrap();
        let mode = RunMode::New {
            session_id: SessionId::from_str(SESSION).unwrap(),
        };
        let end = tracing::instrument::WithSubscriber::with_subscriber(
            run_of_session(&rig, &run, mode, RunWhy::FirstRun, "context-from-file"),
            tracing::Dispatch::new(subscriber),
        )
        .await;
        assert_eq!(end, done());
        let text = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
        assert!(
            text.contains("WARN") && text.contains("the usage of a run was not written to the history"),
            "{text}"
        );
        assert!(text.contains("history_record_incomplete"), "{text}");
        assert!(text.contains("history writer is unavailable"), "{text}");
    }

    // Rule: an exit the history refuses is logged as a warning with its cause, and the run ends as it would have.
    #[tokio::test]
    async fn an_exit_the_history_refuses_is_logged_as_a_warning_with_its_cause_and_the_run_ends() {
        let mut rig = rig(Tree::Repository, Kind::Database).await;
        // The writer stops before the run: the exit of the run has no writer to go to.
        rig.started.take().unwrap().writer.close().unwrap();
        let kept = Kept::default();
        let logs = kept.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || logs.clone())
            .with_ansi(false)
            .finish();
        let run = RunId::from_str("run-20261112-100006-r6r6").unwrap();
        let mode = RunMode::New {
            session_id: SessionId::from_str(SESSION).unwrap(),
        };
        let end = tracing::instrument::WithSubscriber::with_subscriber(
            run_of_session(&rig, &run, mode, RunWhy::FirstRun, "done"),
            tracing::Dispatch::new(subscriber),
        )
        .await;
        assert_eq!(end, done());
        let text = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
        assert!(
            text.contains("WARN") && text.contains("the exit of a run was not written to the history"),
            "{text}"
        );
        assert!(text.contains("history_record_incomplete"), "{text}");
        assert!(text.contains("history writer is unavailable"), "{text}");
    }

    // Rule: a run leaves its outcome in its own directory, whole and independent of the history: the context of its last model
    // call, and its final message whole. The owner decides on a session's bound from this file first.
    #[tokio::test]
    async fn a_run_leaves_its_last_context_and_its_final_message_in_its_own_outcome_file() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        std::fs::write(rig.worktree.path().join(".fake-context"), "200000").unwrap();
        let run = RunId::from_str("run-20261112-100005-o0o0").unwrap();
        let end = run_of_session(
            &rig,
            &run,
            RunMode::New {
                session_id: SessionId::from_str(SESSION).unwrap(),
            },
            RunWhy::FirstRun,
            "context-from-file",
        )
        .await;
        assert_eq!(end, done());

        let path = rig.home.run_dir(&rig.task, &run).join("outcome.json");
        let text = std::fs::read_to_string(&path).expect("the outcome file of the run");
        let outcome: serde_json::Value = serde_json::from_str(&text).expect("an outcome in JSON");
        assert_eq!(outcome["last_context"], 200_000, "{text}");
        assert!(
            outcome["final_message"]
                .as_str()
                .is_some_and(|message| message.contains("STATUS: DONE")),
            "{text}"
        );
    }

    /// The context file of the task as JSON, or `None` when the run wrote none.
    fn context_file(rig: &Rig) -> Option<serde_json::Value> {
        let path = rig.home.records_dir(&rig.task).join("context.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => panic!("{}: {error}", path.display()),
        };
        Some(serde_json::from_str(&text).expect("the context file is JSON"))
    }

    // Rule: a run whose stream tells the context of its model calls leaves the latest in `records/<task>/context.json`,
    // with its run and its session, for the daemon to read while the run goes on.
    #[tokio::test]
    async fn a_run_leaves_the_latest_context_of_its_calls_in_the_context_file_of_its_task() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let run = RunId::from_str("run-20261112-100006-c1c1").unwrap();
        let mode = RunMode::New {
            session_id: SessionId::from_str(SESSION).unwrap(),
        };

        let end = run_of_session(&rig, &run, mode, RunWhy::FirstRun, "two-contexts").await;

        assert_eq!(end, done());
        assert_eq!(
            context_file(&rig),
            Some(serde_json::json!({"run": run.as_str(), "session": SESSION, "context": 200}))
        );
    }

    // Rule: a run whose stream tells no context (the codex CLI tells none) leaves no context file.
    #[tokio::test]
    async fn a_run_that_tells_no_context_leaves_no_context_file() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let run = RunId::from_str("run-20261112-100007-c2c2").unwrap();
        let mode = RunMode::New {
            session_id: SessionId::from_str(SESSION).unwrap(),
        };

        let end = run_of_session(&rig, &run, mode, RunWhy::FirstRun, "done").await;

        assert_eq!(end, done());
        assert_eq!(context_file(&rig), None);
    }

    // Rule: the file names the run that wrote it, also when the next run of the task reaches the same size: the daemon
    // ignores a file of another run.
    #[tokio::test]
    async fn the_next_run_of_a_task_puts_its_own_run_in_the_context_file_at_the_same_size() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        std::fs::write(rig.worktree.path().join(".fake-context"), "200").unwrap();
        let first = RunId::from_str("run-20261112-100008-c3c3").unwrap();
        let second = RunId::from_str("run-20261112-100009-c4c4").unwrap();
        let session = SessionId::from_str(SESSION).unwrap();

        let end = run_of_session(
            &rig,
            &first,
            RunMode::New {
                session_id: session.clone(),
            },
            RunWhy::FirstRun,
            "context-from-file",
        )
        .await;
        assert_eq!(end, done());
        let end = run_of_session(
            &rig,
            &second,
            RunMode::Resume { session_id: session },
            RunWhy::WakeUp,
            "context-from-file",
        )
        .await;

        assert_eq!(end, done());
        assert_eq!(
            context_file(&rig),
            Some(serde_json::json!({"run": second.as_str(), "session": SESSION, "context": 200}))
        );
    }

    // Rule: a model call that tells no usage after the one that told the context does not take the context away from the
    // file: the session holds what the call before it told.
    #[tokio::test]
    async fn a_message_without_usage_after_the_context_leaves_the_context_in_the_file() {
        let rig = rig(Tree::Repository, Kind::Database).await;
        let run = RunId::from_str("run-20261112-100010-c5c5").unwrap();
        let mode = RunMode::New {
            session_id: SessionId::from_str(SESSION).unwrap(),
        };

        let end = run_of_session(&rig, &run, mode, RunWhy::FirstRun, "context-then-chatter").await;

        assert_eq!(end, done());
        assert_eq!(
            context_file(&rig),
            Some(serde_json::json!({"run": run.as_str(), "session": SESSION, "context": 130_000}))
        );
    }
}
