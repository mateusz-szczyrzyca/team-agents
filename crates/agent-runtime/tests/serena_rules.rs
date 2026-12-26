//! The reminder of Serena reads the rules file of the repository a run works on: `[serena] remind_after` of
//! `rules/a.toml` is the bound for a run in a worktree of repository `a`, not the value of `agents.toml`.

#[cfg(test)]
mod serena_rules {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::process::Command;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::config::{AbsolutePath, CliArgs, CommandLine, Config, Language, Secrets};
    use agent_core::history::{AgentIdentity, EventRecord, HistoryEvent, MaxTextBytes, Record, RunStart, RunWhy};
    use agent_core::ids::{BranchName, Clock, RunId, TaskId, TeamId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::Timestamp;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::history::{History, HistoryDb, Reader, Setup, Started, TracingReporter};
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// The time of the clock of every test.
    const NOW: &str = "2026-11-24T10:00:00Z";

    /// The session the stand-in names first.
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

    fn fake_cli() -> String {
        format!("{}/tests/fixtures/run/fake-claude.sh", env!("CARGO_MANIFEST_DIR"))
    }

    /// Runs `git` in `dir`, dated and identified as the fixture author.
    fn git(dir: &Path, args: &[&str]) {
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
    }

    /// A run in a worktree of repository `a`, whose rules file `rules` is laid over the configuration.
    struct Rig {
        _home_dir: tempfile::TempDir,
        home: Home,
        worktree: PathBuf,
        engine: RunEngine,
        history: History,
        _started: Option<Started>,
        run: RunId,
        task: TaskId,
        team: TeamId,
    }

    use std::path::PathBuf;

    /// Builds the home of the test with `rules` as the rules file of repository `a`, and the engine with the
    /// configuration the rules give it.
    async fn rig(rules: &str) -> Rig {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let text = format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n[repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
            fake_cli()
        );
        let mut map = BTreeMap::new();
        map.insert("a".parse::<agent_core::config::RepoName>().unwrap(), rules.to_owned());
        let config = Config::for_repos(&text, &map).unwrap().into_config_with_effective();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let task = TaskId::from_str("task-20261124-100000-t1t1").unwrap();
        let worktree_dir = home.worktree_dir(&"a".parse().unwrap(), &task);
        std::fs::create_dir_all(&worktree_dir).unwrap();
        let worktree = std::fs::canonicalize(&worktree_dir).unwrap();
        git(&worktree, &["init", "-q", "-b", "main"]);
        std::fs::write(worktree.join("README.md"), "hello\n").unwrap();
        git(&worktree, &["add", "README.md"]);
        git(&worktree, &["commit", "-q", "-m", "first"]);
        std::fs::write(worktree.join(".git/info/exclude"), ".fake-*\n").unwrap();
        let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
        let started = History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(1024).unwrap(),
            },
        )
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::default()),
            supervisor: Supervisor::new(NonZeroUsize::new(4).unwrap()),
            clock: SharedClock::new(FixedClock(now().as_utc())),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(20),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/opt/bin")),
        })
        .with_history(started.history.clone());
        Rig {
            _home_dir: home_dir,
            home,
            worktree,
            engine,
            history: started.history.clone(),
            _started: Some(started),
            run: RunId::from_str("run-20261124-100001-r1r1").unwrap(),
            task,
            team: TeamId::from_str("team-20261124-100000-t0t0").unwrap(),
        }
    }

    impl Rig {
        /// Records the run's start, as the owner does before the engine runs it.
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
                worktree: abs(&self.worktree),
                branch: BranchName::from_str("main").unwrap(),
                session: None,
            })));
        }

        fn job(&self) -> RunJob {
            let mut mcp_servers = BTreeMap::new();
            mcp_servers.insert(
                agent_core::cli::McpServerKind::Serena,
                CommandLine::try_from(vec!["serena".to_owned(), "start-mcp-server".to_owned()]).unwrap(),
            );
            RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: self.task.clone(),
                run: self.run.clone(),
                cli: CliKind::Claude,
                model: None,
                extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
                mode: agent_core::cli::RunMode::New {
                    session_id: SESSION.parse().unwrap(),
                },
                prompt: "Do the item.".to_owned(),
                working_dir: abs(&self.worktree),
                identity: CommitIdentity::new("claude-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
                mcp_servers,
                context: None,
                output: None,
            }
        }

        /// Runs the stand-in with `scenario` to its end and asserts the run went to its end.
        async fn run(&self, scenario: &str) {
            std::fs::write(self.worktree.join(".fake-scenario"), scenario).unwrap();
            self.record_run_start();
            let verdict = self.engine.run(self.job(), &CancellationToken::new()).await.unwrap();
            assert!(
                matches!(verdict, RunVerdict::Finished(_)),
                "the run goes to its end: {verdict:?}"
            );
        }

        /// The reminder records of the run's history, in order.
        fn reminder_records(&self) -> Vec<EventRecord> {
            self.history.flush();
            Reader::open(&self.home.history_file())
                .unwrap()
                .team_records(&self.team)
                .unwrap()
                .into_iter()
                .filter_map(|sequenced| match sequenced.record {
                    Record::Event(event) => Some(*event),
                    _ => None,
                })
                .filter(|record| matches!(record.event, HistoryEvent::SerenaReminded { .. }))
                .collect()
        }
    }

    // Rule: the bound of the reminder comes from the rules file of the repository the run's worktree is in.
    // The scenario reads three answers of Serena; the global configuration sets no bound, so only the rules
    // file can make the reminder come at three.
    #[tokio::test]
    async fn the_serena_bound_comes_from_the_repository_rules() {
        let rig = rig("[serena]\nremind_after = 3\n").await;

        rig.run("serena-three").await;

        let told = rig.reminder_records();
        assert_eq!(told.len(), 1, "one reminder record: {told:?}");
        let HistoryEvent::SerenaReminded { searches, .. } = &told.first().unwrap().event else {
            panic!("a reminder: {told:?}");
        };
        assert_eq!(*searches, 3);
    }

    /// Creates the worktree of `repo` for `task` in `home`, a repository with one commit on `main`.
    fn init_worktree(home: &Home, repo: &str, task: &TaskId) -> std::path::PathBuf {
        let worktree_dir = home.worktree_dir(&repo.parse().unwrap(), task);
        std::fs::create_dir_all(&worktree_dir).unwrap();
        let worktree = std::fs::canonicalize(&worktree_dir).unwrap();
        git(&worktree, &["init", "-q", "-b", "main"]);
        std::fs::write(worktree.join("README.md"), "hello\n").unwrap();
        git(&worktree, &["add", "README.md"]);
        git(&worktree, &["commit", "-q", "-m", "first"]);
        std::fs::write(worktree.join(".git/info/exclude"), ".fake-*\n").unwrap();
        worktree
    }

    /// Runs the stand-in with `scenario` in `worktree` as the run `run` of `task`, to its end.
    async fn run_in(rig: &Rig, worktree: &Path, task: &TaskId, run: &RunId, scenario: &str) {
        std::fs::write(worktree.join(".fake-scenario"), scenario).unwrap();
        rig.history.record(Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: rig.team.clone(),
            task: task.clone(),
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
            worktree: abs(worktree),
            branch: BranchName::from_str("main").unwrap(),
            session: None,
        })));
        let mut mcp_servers = BTreeMap::new();
        mcp_servers.insert(
            agent_core::cli::McpServerKind::Serena,
            CommandLine::try_from(vec!["serena".to_owned(), "start-mcp-server".to_owned()]).unwrap(),
        );
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
            mode: agent_core::cli::RunMode::New {
                session_id: SESSION.parse().unwrap(),
            },
            prompt: "Do the item.".to_owned(),
            working_dir: abs(worktree),
            identity: CommitIdentity::new("claude-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
            mcp_servers,
            context: None,
            output: None,
        };
        let verdict = rig.engine.run(job, &CancellationToken::new()).await.unwrap();
        assert!(
            matches!(verdict, RunVerdict::Finished(_)),
            "the run goes to its end: {verdict:?}"
        );
    }

    /// A rig whose configuration has repository `a` with `rules` and repository `b` without rules, in one
    /// configuration. Returns the rig, whose worktree is of `a`, and the worktree of `b` for task `t2`.
    async fn rig_with_other_repository(rules: &str) -> (Rig, std::path::PathBuf) {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let text = format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n[repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n[repos.b]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
            fake_cli()
        );
        let mut map = BTreeMap::new();
        map.insert("a".parse::<agent_core::config::RepoName>().unwrap(), rules.to_owned());
        let config = Config::for_repos(&text, &map).unwrap().into_config_with_effective();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let task = TaskId::from_str("task-20261124-100000-t1t1").unwrap();
        let worktree = init_worktree(&home, "a", &task);
        let other_task = TaskId::from_str("task-20261124-100002-t2t2").unwrap();
        let other = init_worktree(&home, "b", &other_task);
        let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
        let started = History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(1024).unwrap(),
            },
        )
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::default()),
            supervisor: Supervisor::new(NonZeroUsize::new(4).unwrap()),
            clock: SharedClock::new(FixedClock(now().as_utc())),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(20),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/opt/bin")),
        })
        .with_history(started.history.clone());
        let rig = Rig {
            _home_dir: home_dir,
            home,
            worktree,
            engine,
            history: started.history.clone(),
            _started: Some(started),
            run: RunId::from_str("run-20261124-100001-r1r1").unwrap(),
            task,
            team: TeamId::from_str("team-20261124-100000-t0t0").unwrap(),
        };
        (rig, other)
    }

    // Rule: the rules of `a` set its reminder bound; `b` in the same configuration keeps the global bound, which
    // is none, so its run gets no reminder for the same scenario that reminds `a` three times.
    #[tokio::test]
    async fn the_serena_bound_of_another_repository_is_the_global_one() {
        let (rig, other) = rig_with_other_repository("[serena]\nremind_after = 3\n").await;
        let other_task = TaskId::from_str("task-20261124-100002-t2t2").unwrap();
        let other_run = RunId::from_str("run-20261124-100003-r3r3").unwrap();

        rig.run("serena-three").await;
        run_in(&rig, &other, &other_task, &other_run, "serena-three").await;

        let told = rig.reminder_records();
        assert_eq!(told.len(), 1, "one reminder, from `a` only: {told:?}");
        let HistoryEvent::SerenaReminded { searches, .. } = &told.first().unwrap().event else {
            panic!("a reminder: {told:?}");
        };
        assert_eq!(*searches, 3);
    }
}
