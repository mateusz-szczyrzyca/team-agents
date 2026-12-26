//! The reasons a run gives for starting without a working commit guard, as the log and the note
//! `<run_dir>/commit-guard-off` tell them: a binary that is not executable, the error that kept the hooks from being
//! made, a run directory that does not exist yet, and a run outside a task worktree.

#[cfg(test)]
mod run_commit_guard_off_reasons {
    use std::collections::{BTreeMap, HashMap};
    use std::num::NonZeroUsize;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};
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
    use tracing::{Event, Subscriber};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};

    /// A clock that stands still.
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

    /// One logged event: its `event` field and its other fields as text.
    #[derive(Debug, Clone)]
    struct Logged {
        name: String,
        fields: HashMap<String, String>,
    }

    /// The fields of one event, as text.
    #[derive(Default)]
    struct Fields(HashMap<String, String>);

    impl Visit for Fields {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
    }

    /// Shares every event that has an `event` field with the test.
    #[derive(Debug, Clone, Default)]
    struct Recorder {
        events: Arc<Mutex<Vec<Logged>>>,
    }

    impl Recorder {
        fn named(&self, name: &str) -> Vec<Logged> {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|logged| logged.name == name)
                .cloned()
                .collect()
        }
    }

    impl<S: Subscriber> Layer<S> for Recorder {
        fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            let Some(name) = fields.0.remove("event") else {
                return;
            };
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Logged { name, fields: fields.0 });
        }
    }

    fn absolute(path: &Path) -> AbsolutePath {
        path.to_str().unwrap().parse().unwrap()
    }

    /// The state of the `agent` binary the run is given.
    #[derive(Debug, Clone, Copy)]
    enum Agent {
        Executable,
        NotExecutable,
        Missing,
    }

    /// The `commit_guard` setting of the repository.
    #[derive(Debug, Clone, Copy)]
    enum Guard {
        /// The default: the guard is on.
        On,
        /// `commit_guard = false`.
        Disabled,
    }

    /// What the run's surroundings are.
    #[derive(Debug, Clone, Copy)]
    struct Setup {
        agent: Agent,
        cli: CliKind,
        /// Whether the working directory is a git repository.
        repository: bool,
        /// Whether `<run_dir>/hooks` is a file, so that the hooks cannot be made.
        hooks_blocked: bool,
        /// Whether the working directory is the worktree of a task of the home.
        in_worktree: bool,
        /// Whether the repository switches the commit guard off.
        guard: Guard,
    }

    impl Setup {
        const fn working() -> Self {
            Self {
                agent: Agent::Executable,
                cli: CliKind::Claude,
                repository: true,
                hooks_blocked: false,
                in_worktree: true,
                guard: Guard::On,
            }
        }
    }

    /// What a run left.
    struct Outcome {
        _dirs: Vec<tempfile::TempDir>,
        note: PathBuf,
        agent_path: PathBuf,
        recorder: Recorder,
        task: TaskId,
        run: RunId,
    }

    impl Outcome {
        fn note_lines(&self) -> Vec<String> {
            std::fs::read_to_string(&self.note)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    /// A run engine whose CLI of kind `cli` is a fake, with the `agent` binary looked for in `bin_dir`.
    async fn engine(cli: CliKind, store: &Arc<StateStore>, bin_dir: &Path, guard: Guard) -> RunEngine {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/run");
        let (cli_key, fake) = match cli {
            CliKind::Codex => ("codex", fixtures.join("fake-codex.sh")),
            _ => ("claude", fixtures.join("fake-claude.sh")),
        };
        let config = Config::from_toml_str(&format!(
            "[binaries]\n{cli_key} = \"{}\"\n\n[repos.\"example-com\"]\nbase_branch = \"main\"\ngate = [\"true\"]\n{checks}",
            fake.display(),
            checks = match guard {
                Guard::On => "",
                Guard::Disabled => "\n[repos.\"example-com\".checks]\ncommit_guard = false\n",
            },
        ))
        .unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        RunEngine::new(EngineParts {
            store: Arc::clone(store),
            config: Arc::new(config),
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
            agent_binary_dir: absolute(bin_dir),
        })
    }

    async fn run_with(setup: Setup) -> Outcome {
        let (home_dir, bin_dir, outside) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let home = Home::new(&absolute(home_dir.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let task: TaskId = "task-20261112-100000-t1t1".parse().unwrap();
        let run: RunId = "run-20261112-100001-r1r1".parse().unwrap();
        let repo: RepoName = "example-com".parse().unwrap();

        let tree = if setup.in_worktree {
            let worktree = home.worktree_dir(&repo, &task);
            std::fs::create_dir_all(&worktree).unwrap();
            worktree.canonicalize().unwrap()
        } else {
            outside.path().canonicalize().unwrap()
        };
        if setup.repository {
            let init = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false", "init", "-q", "-b", "main"])
                .current_dir(&tree)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(init.status.success(), "git init failed: {init:?}");
        }
        let agent_path = bin_dir.path().join("agent");
        let mode = match setup.agent {
            Agent::Executable => Some(0o755),
            Agent::NotExecutable => Some(0o644),
            Agent::Missing => None,
        };
        if let Some(mode) = mode {
            std::fs::write(&agent_path, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&agent_path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        if setup.hooks_blocked {
            let hooks = home.run_dir(&task, &run).join("hooks");
            std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
            std::fs::write(&hooks, "not a directory\n").unwrap();
        }

        let engine = engine(setup.cli, &store, bin_dir.path(), setup.guard).await;
        std::fs::write(tree.join(".fake-scenario"), "done").unwrap();
        let session_id: SessionId = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: setup.cli,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New { session_id },
            prompt: "Do nothing.".to_owned(),
            working_dir: absolute(&tree),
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
        Outcome {
            note: home.commit_guard_off_file(&task, &run),
            _dirs: vec![home_dir, bin_dir, outside],
            agent_path,
            recorder,
            task,
            run,
        }
    }

    // Rule: an `agent` file that is no executable leaves the hook without a guard, and the run says `no_binary`.
    #[tokio::test]
    async fn a_binary_that_is_not_executable_logs_no_binary() {
        let outcome = run_with(Setup {
            agent: Agent::NotExecutable,
            ..Setup::working()
        })
        .await;

        let logged = outcome.recorder.named("commit_guard_off");
        assert_eq!(logged.len(), 1, "one commit_guard_off expected, got {logged:?}");
        assert_eq!(logged[0].fields.get("reason").map(String::as_str), Some("no_binary"));
        assert_eq!(
            outcome.note_lines(),
            vec!["no_binary".to_owned(), outcome.agent_path.display().to_string()]
        );
    }

    // Rule: the detail of `no_binary` names the path where the binary was looked for.
    #[tokio::test]
    async fn a_missing_binary_logs_its_path_as_the_detail() {
        let outcome = run_with(Setup {
            agent: Agent::Missing,
            ..Setup::working()
        })
        .await;

        let logged = outcome.recorder.named("commit_guard_off");
        assert_eq!(logged.len(), 1, "one commit_guard_off expected, got {logged:?}");
        let fields = &logged[0].fields;
        assert_eq!(fields.get("reason").map(String::as_str), Some("no_binary"));
        assert_eq!(
            fields.get("detail").map(String::as_str),
            Some(outcome.agent_path.display().to_string().as_str())
        );
        assert_eq!(fields.get("task"), Some(&outcome.task.to_string()));
        assert_eq!(fields.get("run"), Some(&outcome.run.to_string()));
    }

    // Rule: when the hooks cannot be made, the detail of `no_hooks` is the error chain, in the log and in the note.
    #[tokio::test]
    async fn hooks_that_cannot_be_made_give_the_error_as_the_detail() {
        let outcome = run_with(Setup {
            hooks_blocked: true,
            ..Setup::working()
        })
        .await;

        let logged = outcome.recorder.named("commit_guard_off");
        assert_eq!(logged.len(), 1, "one commit_guard_off expected, got {logged:?}");
        let fields = &logged[0].fields;
        assert_eq!(fields.get("reason").map(String::as_str), Some("no_hooks"));
        let detail = fields.get("detail").expect("the event has a detail");
        assert!(
            detail.contains("hooks"),
            "the detail names what was being made: {detail}"
        );
        let lines = outcome.note_lines();
        assert_eq!(lines.len(), 2, "the note has a reason and a detail: {lines:?}");
        assert_eq!(lines[0], "no_hooks");
        assert_eq!(&lines[1], detail);
    }

    // Rule: a CLI that writes no file of its own has no run directory yet when the hooks fail; the note is still kept.
    #[tokio::test]
    async fn the_note_is_kept_when_the_run_directory_does_not_exist_yet() {
        let outcome = run_with(Setup {
            cli: CliKind::Codex,
            repository: false,
            ..Setup::working()
        })
        .await;

        let lines = outcome.note_lines();
        assert_eq!(lines.first().map(String::as_str), Some("no_hooks"), "{lines:?}");
        assert_eq!(outcome.recorder.named("commit_guard_off").len(), 1);
    }

    // Rule: a run outside a task worktree says nothing, whatever state its guard is in.
    #[tokio::test]
    async fn a_run_outside_a_worktree_with_no_binary_logs_nothing_and_leaves_no_note() {
        let outcome = run_with(Setup {
            agent: Agent::Missing,
            in_worktree: false,
            ..Setup::working()
        })
        .await;

        assert!(outcome.recorder.named("commit_guard_off").is_empty());
        assert!(!outcome.note.exists(), "no note expected at {:?}", outcome.note);
    }

    // Rule: a repository that switches the guard off gets one `commit_guard_off` with `reason=disabled`, the task and
    // the run, and no detail.
    #[tokio::test]
    async fn a_disabled_guard_logs_disabled_with_the_task_and_the_run() {
        let outcome = run_with(Setup {
            guard: Guard::Disabled,
            ..Setup::working()
        })
        .await;

        let logged = outcome.recorder.named("commit_guard_off");
        assert_eq!(logged.len(), 1, "one commit_guard_off expected, got {logged:?}");
        let fields = &logged[0].fields;
        assert_eq!(fields.get("reason").map(String::as_str), Some("disabled"));
        assert_eq!(fields.get("task"), Some(&outcome.task.to_string()));
        assert_eq!(fields.get("run"), Some(&outcome.run.to_string()));
        assert_eq!(outcome.note_lines(), vec!["disabled".to_owned()]);
    }
}
