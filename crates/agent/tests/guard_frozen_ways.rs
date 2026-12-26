//! The guard against a commit that takes lines out of a test a `RED:` commit froze, through every way a CLI makes a
//! commit: a `GREEN:` commit of the two cases of 22.11, an unprefixed rewrite, a commit from a subdirectory,
//! `git commit -a`, `git commit … -- <path>`, `git commit --amend` and the `TEST-FIX:` commit that is allowed. Each
//! refusal is the guard's status 86 in the run's record of the hook, git's own status 1 and a branch that gained no
//! commit; the `TEST-FIX:` commit is made. The run's `commit-msg` hook records one line for every call of it.

#[cfg(test)]
mod guard_frozen_ways {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, RepoName, Secrets};
    use agent_core::ids::{Clock, TaskId};
    use agent_core::kinds::CliKind;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// The task whose worktree the run commits in.
    const TASK: &str = "task-20261121-190924-k3x9";

    /// The run whose hook writes the record of its calls.
    const RUN: &str = "run-20261112-100001-r1r1";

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

    fn absolute(path: &Path) -> AbsolutePath {
        path.to_str().unwrap().parse().unwrap()
    }

    /// Runs `git` in `dir` as a plain person with no configuration of the machine and returns what it printed. The
    /// `GIT_CONFIG_COUNT` of a run that this test's process happens to live in is taken away: only what this function
    /// passes decides what git does.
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

    /// What one run of the fake `claude` through its way left behind: the worktree, the record of the hook's calls and
    /// the directories of the run.
    struct Trial {
        temp: tempfile::TempDir,
        worktree: PathBuf,
        bin: PathBuf,
        record: PathBuf,
    }

    impl Trial {
        /// The whole text of a file the fake CLI wrote in the worktree, or what git said.
        fn file(&self, name: &str) -> String {
            std::fs::read_to_string(self.worktree.join(name))
                .unwrap()
                .trim()
                .to_owned()
        }

        /// The exit status git gave the commit of the way: 1 when the guard refused it, 0 when it was made.
        fn code(&self) -> String {
            self.file(".fake-commit-code")
        }

        /// The one line per call of the `commit-msg` hook the run's hooks wrote.
        fn calls(&self) -> String {
            std::fs::read_to_string(&self.record).unwrap()
        }

        /// How many commits the branch of the worktree has.
        fn commits(&self) -> String {
            git(&self.worktree, &["rev-list", "--count", "HEAD"])
        }
    }

    /// The configuration of a trial's home: the fake `claude` of the fixtures as the CLI to run, the repository
    /// `example` whose checks name its test files `test_paths`.
    fn configuration(home: &Home, fake: &Path, test_paths: &[&str]) {
        let listed: Vec<String> = test_paths.iter().map(|pattern| format!("\"{pattern}\"")).collect();
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[repos.example.checks]\ntest_paths = [{}]\n",
                fake.display(),
                listed.join(", ")
            ),
        )
        .unwrap();
    }

    /// The engine of a trial's run: the texts of the checkout, a clock that stands still, and `bin`, the directory of
    /// the real `agent` that the run's hook asks.
    async fn engine(home: &Home, fake: &Path, bin: &Path) -> RunEngine {
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let config = Config::from_toml_str(&format!("[binaries]\nclaude = \"{}\"\n", fake.display())).unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        RunEngine::new(EngineParts {
            store,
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
            agent_binary_dir: absolute(bin),
        })
    }

    /// A run of the fake `claude` on `commit-frozen-way <way>`, in the worktree of a task of a temporary home whose
    /// checks name the test files `test_paths`; its plan has `For:` lines, and its hook is the real `agent`.
    async fn trial(test_paths: &[&str], way: &str) -> Trial {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home_path = root.join("home");
        std::fs::create_dir(&home_path).unwrap();
        let home = Home::new(&absolute(&home_path));
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-runtime/tests/fixtures/run/fake-claude.sh");
        configuration(&home, &fake, test_paths);
        std::os::unix::fs::symlink(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            home_path.join("prompts"),
        )
        .unwrap();
        let repo = root.join("example");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "readme\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "Start"]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let task: TaskId = TASK.parse().unwrap();
        let run = RUN.parse().unwrap();
        let record = home.run_dir(&task, &run).join("commit-guard-calls");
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
            "Do it.\n\n1. Work\n[ ] 1.1 First\n    For: R1\n[ ] 1.2 Second\n    For: R1\n",
        )
        .unwrap();
        std::fs::write(worktree.join(".fake-scenario"), format!("commit-frozen-way {way}")).unwrap();
        // The hook the run's git is given runs `agent guard-commit`, found on the `PATH` of the run: the real binary.
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_agent"), bin.join("agent")).unwrap();
        let engine = engine(&home, &fake, &bin).await;
        let session_id: SessionId = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task,
            run,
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
        let RunVerdict::Finished(_) = engine.run(job, &CancellationToken::new()).await.unwrap() else {
            panic!("the fake CLI must finish");
        };
        Trial {
            temp,
            worktree,
            bin,
            record,
        }
    }

    /// The record says the guard refused with status 86, git's status of the refused commit, and the branch gained no
    /// commit: it is where the run was before the commit the way tried.
    fn refusals(trial: &Trial, calls: &str, commits: &str) {
        assert_eq!(trial.code(), "1");
        assert_eq!(trial.commits(), commits);
        assert_eq!(trial.calls(), calls, "commit-guard-calls");
    }

    // Case 1 of 22.11 (daemon 0.60.0): a `GREEN:` commit from an opencode run edited a test a `RED:` commit had frozen.
    #[tokio::test]
    async fn a_green_commit_editing_a_frozen_go_test_is_refused() {
        let trial = trial(&["*_test.go"], "green-go").await;

        refusals(&trial, "guard 0\nguard 86\n", "2");
    }

    // Case 1 of 22.11: that `GREEN:` commit deleted a whole test of a frozen Rust test file.
    #[tokio::test]
    async fn a_green_commit_deleting_a_frozen_rust_test_is_refused() {
        let trial = trial(&["**/tests.rs"], "green-rust").await;

        refusals(&trial, "guard 0\nguard 86\n", "2");
    }

    // Case 2 of 22.11 (daemon 0.60.0): a commit with no prefix reformatted a test file a `RED:` commit had frozen.
    #[tokio::test]
    async fn an_unprefixed_reformat_of_a_frozen_test_is_refused() {
        let trial = trial(&["**/tests/"], "reformat").await;

        refusals(&trial, "guard 0\nguard 86\n", "2");
    }

    #[tokio::test]
    async fn a_commit_from_a_subdirectory_is_refused() {
        let trial = trial(&["**/tests/"], "subdir").await;

        refusals(&trial, "guard 0\nguard 86\n", "2");
    }

    #[tokio::test]
    async fn a_commit_all_is_refused() {
        let trial = trial(&["**/tests/"], "commit-all").await;

        refusals(&trial, "guard 0\nguard 86\n", "2");
    }

    #[tokio::test]
    async fn a_commit_of_named_paths_is_refused() {
        let trial = trial(&["**/tests/"], "named-paths").await;

        refusals(&trial, "guard 0\nguard 86\n", "2");
    }

    #[tokio::test]
    async fn an_amend_is_refused() {
        let trial = trial(&["**/tests/"], "amend").await;

        refusals(&trial, "guard 0\nguard 0\nguard 86\n", "3");
    }

    #[tokio::test]
    async fn a_test_fix_commit_of_the_frozen_test_alone_is_made() {
        let trial = trial(&["**/tests/"], "test-fix").await;

        assert_eq!(trial.code(), "0");
        assert_eq!(trial.commits(), "3");
        assert_eq!(trial.calls(), "guard 0\nguard 0\n", "commit-guard-calls");
    }

    // Rule: every call of the `commit-msg` hook of a run leaves one line in the run's record with what came of it:
    // `guard <status>` when the guard was asked, `skipped other-repo` in another repository, `skipped no-agent` when
    // the binary is gone.
    #[tokio::test]
    async fn every_commit_msg_call_leaves_a_line_with_its_status() {
        let trial = trial(&["**/tests/"], "reformat").await;
        let run_dir = trial.record.parent().unwrap();
        let hooks = format!("core.hooksPath={}", run_dir.join("hooks").display());
        // A commit of another repository while the run's hooks path names the hook: it records itself and runs on.
        let second = trial.temp.path().join("second");
        std::fs::create_dir(&second).unwrap();
        git(&second, &["init", "-q", "-b", "main"]);
        std::fs::write(second.join("note.txt"), "note\n").unwrap();
        git(&second, &["add", "-A"]);
        git(
            &second,
            &["-c", &hooks, "commit", "-q", "-m", "In the second repository"],
        );
        // A commit of the run's worktree after the binary the guard is asked with is gone: it records and commits.
        std::fs::remove_file(trial.bin.join("agent")).unwrap();
        std::fs::write(trial.worktree.join("left.txt"), "left\n").unwrap();
        git(&trial.worktree, &["add", "-A"]);
        git(
            &trial.worktree,
            &["-c", &hooks, "commit", "-q", "-m", "With no guard available"],
        );

        assert_eq!(
            trial.calls(),
            "guard 0\nguard 86\nskipped other-repo\nskipped no-agent\n"
        );
    }
}
