//! A run that starts without a working commit guard logs `commit_guard_off` once and leaves a note in
//! `<run_dir>/commit-guard-off`. The three reasons are `disabled` (the configuration says off), `no_binary`
//! (the `agent` binary is missing) and `no_hooks` (the hooks directory could not be created). A guard that
//! works logs nothing and leaves no note. A run outside a worktree also logs nothing.

#[path = "support/scopes.rs"]
mod scopes;

#[cfg(test)]
mod run_commit_guard_off {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::Arc;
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
    use tracing_subscriber::layer::SubscriberExt;

    use crate::scopes::ScopeRecorder;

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

    fn absolute(path: &Path) -> AbsolutePath {
        path.to_str().unwrap().parse().unwrap()
    }

    fn repo_name() -> RepoName {
        "example-com".parse().unwrap()
    }

    fn task_id() -> TaskId {
        "task-20261112-100000-t1t1".parse().unwrap()
    }

    fn run_id() -> RunId {
        "run-20261112-100001-r1r1".parse().unwrap()
    }

    /// A run of the fake `claude` in a worktree of a task, with a stand-in for `agent` in a `bin`
    /// directory.
    struct Trial {
        _dirs: Vec<tempfile::TempDir>,
        _store: Arc<StateStore>,
        home: Home,
        task: TaskId,
        run: RunId,
    }

    /// Creates a trial with the given guard and agent settings, runs the fake CLI, and returns. The
    /// working directory is inside the home's worktrees directory so that `worktree_of` finds it.
    async fn trial(commit_guard_disabled: bool, agent_present: bool) -> Trial {
        let (temp, tree_temp, bin) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let home = Home::new(&absolute(temp.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let task = task_id();
        let run = run_id();

        // Place the worktree under the home's worktrees directory.
        let worktree = home.worktree_dir(&repo_name(), &task);
        std::fs::create_dir_all(&worktree).unwrap();
        let tree = worktree.canonicalize().unwrap();

        // Initialise a git repository in it.
        let git_out = std::process::Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(["init", "-q", "-b", "main"])
            .current_dir(&tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(git_out.status.success(), "git init failed: {git_out:?}");

        // The agent stand-in (or its absence).
        if agent_present {
            let agent = bin.path().join("agent");
            std::fs::write(&agent, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/run/fake-claude.sh");
        let checks_table = if commit_guard_disabled {
            "\n[repos.\"example-com\".checks]\ncommit_guard = false\n"
        } else {
            ""
        };
        let config_toml = format!(
            "[binaries]\nclaude = \"{}\"\n\n[repos.\"example-com\"]\nbase_branch = \"main\"\ngate = [\"true\"]{checks_table}",
            fake.display(),
        );
        let config = Config::from_toml_str(&config_toml).unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store: Arc::clone(&store),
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
            agent_binary_dir: absolute(bin.path()),
        });
        std::fs::write(tree.join(".fake-scenario"), "done").unwrap();
        let session_id: SessionId = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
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
        let RunVerdict::Finished(_) = engine.run(job, &CancellationToken::new()).await.unwrap() else {
            panic!("the fake CLI must finish");
        };
        Trial {
            _dirs: vec![temp, tree_temp, bin],
            _store: store,
            home,
            task,
            run,
        }
    }

    // Rule: when the commit guard is disabled in the configuration, a run logs `commit_guard_off` and
    // writes `<run_dir>/commit-guard-off` with the reason `disabled`.
    #[tokio::test]
    async fn a_run_with_commit_guard_disabled_logs_and_writes_a_note() {
        let trial = trial(true, true).await;

        let note_path = trial.home.commit_guard_off_file(&trial.task, &trial.run);
        assert!(note_path.is_file(), "commit-guard-off note must exist at {note_path:?}");
        let content = std::fs::read_to_string(&note_path).unwrap();
        assert_eq!(content, "disabled\n");
    }

    // Rule: when the agent binary does not exist, a run logs `commit_guard_off` with the reason
    // `no_binary` and the detail of the missing path.
    #[tokio::test]
    async fn a_run_without_the_agent_binary_logs_and_writes_a_note() {
        let trial = trial(false, false).await;

        let note_path = trial.home.commit_guard_off_file(&trial.task, &trial.run);
        assert!(note_path.is_file(), "commit-guard-off note must exist at {note_path:?}");
        let content = std::fs::read_to_string(&note_path).unwrap();
        assert!(content.starts_with("no_binary\n"), "{content}");
    }

    // Rule: when the commit guard is working (enabled, binary present, hooks installed), no note is
    // written.
    #[tokio::test]
    async fn a_run_with_a_working_guard_writes_no_note() {
        let trial = trial(false, true).await;

        let note_path = trial.home.commit_guard_off_file(&trial.task, &trial.run);
        assert!(
            !note_path.exists(),
            "commit-guard-off note must not exist at {note_path:?}"
        );
    }

    // Rule: a run outside a worktree (its directory is not under the home's worktrees) writes no note.
    #[tokio::test]
    async fn a_run_outside_a_worktree_writes_no_note() {
        let (temp, bin) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let home = Home::new(&absolute(temp.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let task = task_id();
        let run = run_id();

        // No `agent` binary: only the position of the working directory can keep this run silent.
        let tree_dir = tempfile::tempdir().unwrap();
        let tree = tree_dir.path().canonicalize().unwrap();
        std::process::Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(["init", "-q", "-b", "main"])
            .current_dir(&tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();

        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/run/fake-claude.sh");
        let config = Config::from_toml_str(&format!("[binaries]\nclaude = \"{}\"\n", fake.display())).unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store: Arc::clone(&store),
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
            agent_binary_dir: absolute(bin.path()),
        });
        std::fs::write(tree.join(".fake-scenario"), "done").unwrap();
        let session_id: SessionId = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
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
        let RunVerdict::Finished(_) = engine.run(job, &CancellationToken::new()).await.unwrap() else {
            panic!("the fake CLI must finish");
        };

        let note_path = home.commit_guard_off_file(&task, &run);
        assert!(
            !note_path.exists(),
            "commit-guard-off note must not exist at {note_path:?}"
        );
    }

    // Rule: when the hooks directory cannot be created (a file sits in its place), the run logs
    // `commit_guard_off` with `reason=no_hooks` and also logs one `git_call_failed`.
    #[tokio::test]
    async fn a_run_whose_hooks_cannot_be_made_logs_no_hooks() {
        let (temp, _tree_temp, bin) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let home = Home::new(&absolute(temp.path()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let task = task_id();
        let run = run_id();

        // The agent stand-in.
        let agent = bin.path().join("agent");
        std::fs::write(&agent, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Place the worktree under the home's worktrees directory.
        let worktree = home.worktree_dir(&repo_name(), &task);
        std::fs::create_dir_all(&worktree).unwrap();
        let tree = worktree.canonicalize().unwrap();

        let git_out = std::process::Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(["init", "-q", "-b", "main"])
            .current_dir(&tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(git_out.status.success(), "git init failed: {git_out:?}");

        // Pre-create a regular file where the hooks directory would be installed, so that
        // `create_dir_all` fails and `guard_hooks` returns `None`.
        let hooks_path = home.run_dir(&task, &run).join("hooks");
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(&hooks_path, "not a directory\n").unwrap();

        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/run/fake-claude.sh");
        let config = Config::from_toml_str(&format!("[binaries]\nclaude = \"{}\"\n", fake.display())).unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store: Arc::clone(&store),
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
            agent_binary_dir: absolute(bin.path()),
        });
        std::fs::write(tree.join(".fake-scenario"), "done").unwrap();
        let session_id: SessionId = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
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

        let recorder = ScopeRecorder::default();
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(recorder.clone()));
        let verdict =
            tracing::instrument::WithSubscriber::with_subscriber(engine.run(job, &CancellationToken::new()), dispatch)
                .await
                .unwrap();
        let RunVerdict::Finished(_) = verdict else {
            panic!("the fake CLI must finissh");
        };

        // The note gives no_hooks as the reason and the error as the detail.
        let note_path = home.commit_guard_off_file(&task, &run);
        assert!(note_path.is_file(), "commit-guard-off note must exist at {note_path:?}");
        let content = std::fs::read_to_string(&note_path).unwrap();
        let mut lines = content.lines();
        assert_eq!(lines.next(), Some("no_hooks"));
        assert!(lines.next().is_some_and(|detail| !detail.is_empty()), "{content:?}");

        // One `git_call_failed` was logged alongside the `commit_guard_off`.
        let events = recorder.events();
        let git_failures: Vec<_> = events.iter().filter(|e| e.name == "git_call_failed").collect();
        assert_eq!(git_failures.len(), 1, "one git_call_failed expected, got {events:?}");
        let guard_offs: Vec<_> = events.iter().filter(|e| e.name == "commit_guard_off").collect();
        assert_eq!(guard_offs.len(), 1, "one commit_guard_off expected, got {events:?}");

        drop(guard_offs);
        drop(git_failures);
        drop(recorder);
        drop(std::fs::remove_file(&hooks_path));
    }
}
