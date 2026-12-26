//! RED/GREEN regressions for bound-Git runtime adapters: snapshots, exclusions, verification and run engine.

#[cfg(test)]
mod task_git_adapters {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::num::NonZeroUsize;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::ids::{RoundId, RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_core::state::Timestamp;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::identity::{capture, load_for_git};
    use agent_runtime::git::task::{TaskGit, TaskGitIssue};
    use agent_runtime::git::trusted::{BoundaryError, BoundaryIssue};
    use agent_runtime::git::{CommitIdentity, GitError, Revision};
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunError, RunJob, RunTimings, keep_out_of_git_with_git};
    use agent_runtime::sandbox::KernelSupport;
    use agent_runtime::snapshot::{
        PruneRule, SnapshotError, prune_numbered_snapshots_with_git, take_snapshot_with_git,
    };
    use agent_runtime::store::{Home, StateStore};
    use agent_runtime::verification::{VerificationCheckout, VerificationError, VerificationRequest};
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("utf8 path")).expect("absolute path")
    }

    fn raw_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8(out.stdout).expect("utf8").trim().to_owned()
    }

    struct Fixture {
        root: TempDir,
        home: Home,
        worktree: AbsolutePath,
        planted: PathBuf,
        marker: PathBuf,
        task: TaskId,
        head: agent_core::state::CommitId,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempDir::new().expect("tempdir");
            let home_dir = root.path().join("home");
            fs::create_dir_all(&home_dir).expect("home dir");
            let home = Home::new(&abs(&home_dir));
            let repo = root.path().join("repo");
            fs::create_dir_all(&repo).expect("repo dir");
            raw_git(&repo, &["init", "-q"]);
            raw_git(
                &repo,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "initial",
                ],
            );
            let head = raw_git(&repo, &["rev-parse", "HEAD"]).parse().expect("commit id");
            let task = TaskId::from_str("task-20261211-140113-4jfi").expect("task id");
            let worktree_path = home.worktrees_dir().join("repo").join(task.as_str());
            fs::create_dir_all(worktree_path.parent().expect("parent")).expect("worktrees parent");
            raw_git(
                &repo,
                &["worktree", "add", "-qb", "work", worktree_path.to_str().expect("utf8")],
            );
            capture(&home, &worktree_path).expect("capture task worktree");

            let planted = root.path().join("planted.git");
            fs::create_dir_all(&planted).expect("planted dir");
            raw_git(&planted, &["init", "-q", "--bare"]);
            let marker = root.path().join("pwned");
            let script = root.path().join("fsmonitor.sh");
            fs::write(&script, format!("#!/bin/sh\necho pwn > '{}'\n", marker.display())).expect("script");
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).expect("chmod");
            raw_git(&planted, &["config", "core.fsmonitor", script.to_str().expect("utf8")]);

            Self {
                root,
                home,
                worktree: abs(&worktree_path),
                planted,
                marker,
                task,
                head,
            }
        }

        fn tamper_dotgit(&self) {
            fs::write(
                self.worktree.as_path().join(".git"),
                format!("gitdir: {}\n", self.planted.display()),
            )
            .expect("tamper .git");
        }

        fn identity() -> CommitIdentity {
            CommitIdentity::new("Test".into(), "test@example.com".into(), None)
        }
    }

    #[tokio::test]
    async fn task_git_snapshot_and_exclude_adapters_enforce_bound_git() {
        let fixture = Fixture::new();
        fixture.tamper_dotgit();
        let factory = TaskGit::new(fixture.home.clone());
        let git = factory.git(&fixture.task, &fixture.worktree, Fixture::identity());
        let round = RoundId::from_str("round-20261211-140113-abcd").expect("round id");
        let at = Timestamp::from_str("2026-12-11T15:00:00Z").expect("timestamp");

        let snap = take_snapshot_with_git(&git, &round, &fixture.task, at, 1024).await;
        assert!(
            matches!(
                snap,
                Err(SnapshotError::Git {
                    source: GitError::Boundary(BoundaryError::Refused {
                        issue: BoundaryIssue::WrongTarget,
                        ..
                    }),
                    ..
                })
            ),
            "expected WrongTarget from take_snapshot_with_git, got {snap:?}"
        );

        let rounds = BTreeSet::from([round]);
        let pruned = prune_numbered_snapshots_with_git(&git, PruneRule::Rounds(&rounds)).await;
        assert!(pruned.failure.is_some(), "expected prune failure on tampered worktree");

        let exclude = keep_out_of_git_with_git(&git, &[".agent/".to_owned()]).await;
        assert!(exclude.is_err(), "expected exclude failure on tampered worktree");

        assert!(!fixture.marker.exists(), "planted fsmonitor must never run");
        let refusal = factory.check(&fixture.task).expect_err("sticky refusal");
        assert_eq!(refusal.issue, TaskGitIssue::Refused(BoundaryIssue::WrongTarget));
    }

    #[tokio::test]
    async fn task_git_verification_prepare_with_git_records_identity_and_uses_bound_source_git() {
        let fixture = Fixture::new();
        let factory = TaskGit::new(fixture.home.clone());
        let verify_dir = fixture.home.root().join("verify").join(fixture.task.as_str()).join("1");
        let lock = fixture.root.path().join("lock");
        let temp = fixture.root.path().join("tmp");
        fs::create_dir_all(&temp).expect("tmp");
        let verify_config = Config::from_toml_str("[verify]\nsandbox = false\n").expect("verify config");
        let policy = *verify_config.verify();
        let source_git = factory.git(&fixture.task, &fixture.worktree, Fixture::identity());

        let checkout = VerificationCheckout::prepare_with_git(
            VerificationRequest {
                directory: abs(&verify_dir),
                source: fixture.worktree.clone(),
                head: fixture.head.clone(),
                policy,
                test_lock: abs(&lock),
                temporary_root: abs(&temp),
                support: KernelSupport::NoLandlock,
            },
            source_git,
            &fixture.home,
        )
        .await
        .expect("prepare verification checkout");

        // Protected verification identity must be recorded immediately after creation.
        let loaded = load_for_git(&fixture.home, checkout.checkout().as_path());
        assert!(
            loaded.is_ok(),
            "verification checkout identity must be recorded: {loaded:?}"
        );

        // Tampering the verification checkout's .git must refuse bound inspection and attribute to task.
        fs::write(
            checkout.checkout().as_path().join(".git"),
            format!("gitdir: {}\n", fixture.planted.display()),
        )
        .expect("tamper verification .git");
        let verify_git = factory.git(&fixture.task, checkout.checkout(), Fixture::identity());
        let inspect = verify_git.rev_parse(&Revision::Head).await;
        assert!(
            matches!(
                inspect,
                Err(GitError::Boundary(BoundaryError::Refused {
                    issue: BoundaryIssue::WrongTarget,
                    ..
                }))
            ),
            "expected WrongTarget on tampered verification checkout, got {inspect:?}"
        );
        assert!(!fixture.marker.exists(), "planted fsmonitor must never run");
        assert_eq!(
            factory.check(&fixture.task).expect_err("task refusal").issue,
            TaskGitIssue::Refused(BoundaryIssue::WrongTarget)
        );
        checkout.close().await.expect("close verification checkout");

        // Tampering the source worktree must refuse prepare_with_git before running git.
        fixture.tamper_dotgit();
        let factory2 = TaskGit::new(fixture.home.clone());
        let source_git2 = factory2.git(&fixture.task, &fixture.worktree, Fixture::identity());
        let verify_dir2 = fixture.home.root().join("verify").join(fixture.task.as_str()).join("2");
        let blocked = VerificationCheckout::prepare_with_git(
            VerificationRequest {
                directory: abs(&verify_dir2),
                source: fixture.worktree.clone(),
                head: fixture.head.clone(),
                policy,
                test_lock: abs(&lock),
                temporary_root: abs(&temp),
                support: KernelSupport::NoLandlock,
            },
            source_git2,
            &fixture.home,
        )
        .await;
        assert!(
            matches!(
                blocked,
                Err(VerificationError::Git {
                    source: GitError::Boundary(BoundaryError::Refused {
                        issue: BoundaryIssue::WrongTarget,
                        ..
                    }),
                    ..
                })
            ),
            "expected WrongTarget from tampered source prepare_with_git, got {blocked:?}"
        );
        assert!(!fixture.marker.exists(), "planted fsmonitor must never run");
    }

    #[tokio::test]
    async fn task_git_run_engine_with_task_git_refuses_prelaunch_before_spawning_cli() {
        let fixture = Fixture::new();
        fixture.tamper_dotgit();
        let cli_marker = fixture.root.path().join("cli-ran");
        let fake_cli = fixture.root.path().join("fake-claude.sh");
        fs::write(
        &fake_cli,
        format!(
            "#!/bin/sh\necho ran > '{}'\nprintf '{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"STATUS: DONE\"}}\\n'\n",
            cli_marker.display()
        ),
    )
    .expect("fake cli");
        fs::set_permissions(&fake_cli, fs::Permissions::from_mode(0o700)).expect("chmod fake cli");

        let config_toml = format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n",
            fake_cli.display()
        );
        let config = Config::from_toml_str(&config_toml).expect("config");
        let store = Arc::new(StateStore::open(fixture.home.clone()).await.expect("store"));
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .expect("prompts");
        let factory = TaskGit::new(fixture.home.clone());
        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::parse("", 0o600).expect("secrets")),
            supervisor: Supervisor::new(NonZeroUsize::new(4).expect("nonzero")),
            clock: SharedClock::new(agent_runtime::clock::SystemClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                hang: Duration::from_secs(30),
                stop_grace: Duration::from_secs(2),
                poll: Duration::from_millis(20),
            },
            agent_binary_dir: abs(fixture.root.path()),
        })
        .with_task_git(factory.clone());

        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: fixture.task.clone(),
            run: RunId::from_str("run-20261211-140113-0001").expect("run id"),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::try_from(Vec::<String>::new()).expect("args"),
            mode: RunMode::New {
                session_id: SessionId::from_str("550e8400-e29b-41d4-a716-446655440000").expect("session"),
            },
            prompt: "do work".to_owned(),
            working_dir: fixture.worktree.clone(),
            identity: Fixture::identity(),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };

        let result = engine.run(job, &CancellationToken::new()).await;

        assert!(
            matches!(result, Err(RunError::GitBoundary(ref refusal)) if refusal.task == fixture.task),
            "expected RunError::GitBoundary, got {result:?}"
        );
        assert!(
            !cli_marker.exists(),
            "CLI must never spawn after prelaunch boundary refusal"
        );
        assert!(!fixture.marker.exists(), "planted fsmonitor must never run");
        assert_eq!(
            factory.check(&fixture.task).expect_err("sticky refusal").issue,
            TaskGitIssue::Refused(BoundaryIssue::WrongTarget)
        );
    }
}
