//! The second look at a run: each commit the run made is judged again when its process is gone, so a commit that got
//! past the guard's hook (`--no-verify`, `-c core.hooksPath=`, a cleaned environment) is named in the log and in the
//! run's note by the end of its run. The run is the fake `claude` of the fixtures in the worktree of a task, with the
//! real `agent` as the guard of its hook.

#[cfg(test)]
mod guard_bypass_process {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, RepoName, Secrets};
    use agent_core::ids::{Clock, RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, SubscriberExt};

    /// The task whose worktree the run commits in.
    const TASK: &str = "task-20261121-190924-k3x9";

    /// The run that is judged at its end.
    const RUN: &str = "run-20261112-100001-r1r1";

    /// The test file the scenarios freeze and then take a line out of.
    const FROZEN: &str = "src/rounds/tests/publish_failures.rs";

    /// A clock that stands still: the run does not read it for anything the test looks at.
    #[derive(Debug, Clone)]
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> UtcDateTime {
            "2026-11-12T10:00:00Z"
                .parse::<agent_core::state::Timestamp>()
                .unwrap()
                .as_utc()
        }
    }

    /// The fields of one log event the daemon wrote, `event` first.
    #[derive(Debug, Clone, Default)]
    struct Logged {
        fields: BTreeMap<String, String>,
    }

    impl Logged {
        fn event(&self) -> &str {
            self.fields.get("event").map_or("", String::as_str)
        }
    }

    impl Visit for Logged {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.fields.insert(
                field.name().to_owned(),
                format!("{value:?}").trim_matches('"').to_owned(),
            );
        }
    }

    /// Collects every event of the run's tracing.
    #[derive(Debug, Clone, Default)]
    struct Recorder {
        events: Arc<Mutex<Vec<Logged>>>,
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Recorder {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            let mut logged = Logged::default();
            event.record(&mut logged);
            self.events.lock().unwrap().push(logged);
        }
    }

    fn absolute(path: &Path) -> AbsolutePath {
        path.to_str().unwrap().parse().unwrap()
    }

    /// Runs `git` in `dir` as a plain person with no configuration of the machine and returns what it printed.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_COUNT", "0")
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
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// What a run of the fake `claude` left behind.
    struct Trial {
        _temp: tempfile::TempDir,
        worktree: PathBuf,
        note: PathBuf,
        events: Vec<Logged>,
    }

    impl Trial {
        /// The `commit_guard_bypassed` events of the run.
        fn bypassed(&self) -> Vec<&Logged> {
            self.events
                .iter()
                .filter(|event| event.event() == "commit_guard_bypassed")
                .collect()
        }

        /// The commit the branch of the worktree ends at.
        fn head(&self) -> String {
            git(&self.worktree, &["rev-parse", "HEAD"])
        }
    }

    /// The configuration of a trial: the fake `claude`, and the repository `example` with the `checks` table `checks`
    /// holds, if any.
    fn configuration(fake: &Path, checks: Option<&str>) -> String {
        let mut text = format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n\
             [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
            fake.display()
        );
        if let Some(checks) = checks {
            text.push_str("[repos.example.checks]\n");
            text.push_str(checks);
        }
        text
    }

    /// A run of the fake `claude` on `commit-frozen-bypass <way>` in the worktree of a task of a temporary home;
    /// `checks` is the body of its `[repos.example.checks]` table, `None` for a repository without one.
    async fn trial(checks: Option<&str>, way: &str) -> Trial {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home_path = root.join("home");
        std::fs::create_dir(&home_path).unwrap();
        let home = Home::new(&absolute(&home_path));
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-runtime/tests/fixtures/run/fake-claude.sh");
        let configured = configuration(&fake, checks);
        std::fs::write(home.config_file(), &configured).unwrap();
        let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
        std::os::unix::fs::symlink(&prompts, home_path.join("prompts")).unwrap();
        let repo = root.join("example");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "readme\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "Start"]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let task: TaskId = TASK.parse().unwrap();
        let run: RunId = RUN.parse().unwrap();
        let worktree = home.worktree_dir(&"example".parse::<RepoName>().unwrap(), &task);
        std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                worktree.to_str().unwrap(),
                "main",
            ],
        );
        std::fs::create_dir_all(worktree.join(".agent")).unwrap();
        std::fs::write(
            worktree.join(".agent/plan.md"),
            "Do it.\n\n1. Work\n[ ] 1.1 First\n    For: R1\n",
        )
        .unwrap();
        std::fs::write(worktree.join(".fake-scenario"), format!("commit-frozen-bypass {way}")).unwrap();
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_agent"), bin.join("agent")).unwrap();
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let texts = HarnessPrompts::load(&prompts, &Language::default()).await.unwrap();
        let engine = RunEngine::new(EngineParts {
            store,
            config: Arc::new(Config::from_toml_str(&configured).unwrap()),
            texts: Arc::new(texts),
            secrets: Arc::new(Secrets::default()),
            supervisor: Supervisor::new(NonZeroUsize::MIN),
            clock: SharedClock::new(FixedClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(20),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: absolute(&bin),
        });
        let session_id: SessionId = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New { session_id },
            prompt: "Commit.".to_owned(),
            working_dir: absolute(&worktree),
            identity: CommitIdentity::new("Fixture".to_owned(), "fixture@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };
        let recorder = Recorder::default();
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(recorder.clone()));
        let verdict =
            tracing::instrument::WithSubscriber::with_subscriber(engine.run(job, &CancellationToken::new()), dispatch)
                .await
                .unwrap();
        let RunVerdict::Finished(_) = verdict else {
            panic!("the fake CLI must finish");
        };
        let events = recorder.events.lock().unwrap().clone();
        Trial {
            _temp: temp,
            worktree,
            note: home.commit_guard_bypassed_file(&task, &run),
            events,
        }
    }

    /// The checks of a repository whose test files are the ones under a `tests/` directory.
    const TESTS_DIR: &str = "test_paths = [\"**/tests/\"]\n";

    /// One `commit_guard_bypassed` names the commit the run ended at and the frozen test, and the note lists the same.
    fn assert_caught(trial: &Trial) {
        let head = trial.head();
        let bypassed = trial.bypassed();
        assert_eq!(bypassed.len(), 1, "{:?}", trial.events);
        let logged = bypassed[0];
        assert_eq!(logged.fields.get("commit"), Some(&head));
        assert_eq!(logged.fields.get("paths").map(String::as_str), Some(FROZEN));
        assert_eq!(logged.fields.get("task").map(String::as_str), Some(TASK));
        assert_eq!(logged.fields.get("run").map(String::as_str), Some(RUN));
        let note = std::fs::read_to_string(&trial.note).unwrap();
        assert_eq!(note, format!("{} {FROZEN}\n", head.get(..7).unwrap()));
    }

    /// Nothing was said and no note was written.
    fn assert_silent(trial: &Trial) {
        assert_eq!(trial.bypassed().len(), 0, "{:?}", trial.events);
        assert!(!trial.note.exists());
    }

    #[tokio::test]
    async fn a_commit_with_no_verify_is_caught_at_the_end_of_the_run() {
        assert_caught(&trial(Some(TESTS_DIR), "no-verify").await);
    }

    #[tokio::test]
    async fn a_commit_with_an_empty_hooks_path_is_caught_at_the_end_of_the_run() {
        assert_caught(&trial(Some(TESTS_DIR), "empty-hooks").await);
    }

    #[tokio::test]
    async fn a_commit_in_a_cleaned_environment_is_caught_at_the_end_of_the_run() {
        assert_caught(&trial(Some(TESTS_DIR), "clean-env").await);
    }

    #[tokio::test]
    async fn a_run_whose_commits_all_pass_logs_nothing() {
        assert_silent(&trial(Some(TESTS_DIR), "clean").await);
    }

    #[tokio::test]
    async fn a_test_fix_commit_is_not_reported() {
        assert_silent(&trial(Some(TESTS_DIR), "test-fix").await);
    }

    #[tokio::test]
    async fn a_merge_of_main_is_not_judged() {
        assert_silent(&trial(Some(TESTS_DIR), "merge").await);
    }

    #[tokio::test]
    async fn a_repository_without_checks_is_not_judged() {
        assert_silent(&trial(None, "no-verify").await);
    }
}
