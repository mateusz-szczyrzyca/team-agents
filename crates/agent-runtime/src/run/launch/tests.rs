use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Secrets};

use super::{check_environment, write_file};
use crate::git::CommitIdentity;
use crate::run::RunError;
use crate::store::HOME_VARIABLE;

#[test]
fn check_environment_has_the_agents_secrets_path_and_home_but_no_daemon_secret() {
    let secrets = Secrets::parse(
        "github_token = \"ghp_example\"\n[agent_env]\nAGENT_KEY = \"agent-value\"\n[notification_env]\nNOTIFY_KEY = \"notify-value\"\n",
        0o600,
    )
    .expect("secrets");
    let identity = CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None);
    let binary_dir = AbsolutePath::from_str("/opt/agent/bin").expect("binary dir");

    let env =
        check_environment(&secrets, &binary_dir, &[], Path::new("/home/h/.agents"), &identity).expect("environment");
    let map: BTreeMap<String, String> = env.into_iter().collect();

    assert_eq!(map.get("AGENT_KEY").map(String::as_str), Some("agent-value"));
    assert_eq!(
        map.get("PATH").map(|path| path.split(':').next()),
        Some(Some("/opt/agent/bin"))
    );
    assert_eq!(map.get(HOME_VARIABLE).map(String::as_str), Some("/home/h/.agents"));
    assert!(
        !map.contains_key("NOTIFY_KEY"),
        "a notification secret is not given to a check"
    );
}

#[tokio::test]
async fn write_file_replaces_the_target_atomically_with_mode_600() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nested").join("mcp.json");

    write_file(&path, "old").await.expect("write old");
    let mut old_handle = std::fs::File::open(&path).expect("open old file");

    write_file(&path, "new").await.expect("write new");

    let mut seen_old = String::new();
    old_handle.read_to_string(&mut seen_old).expect("read old handle");
    assert_eq!(seen_old, "old");

    let seen_new = std::fs::read_to_string(&path).expect("read new path");
    assert_eq!(seen_new, "new");

    let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn write_file_leaves_only_the_target_in_its_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("prompt.md");

    write_file(&path, "hello — żółć\n").await.expect("write");

    let mut entries: Vec<OsString> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![OsString::from("prompt.md")]);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "hello — żółć\n");
    let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn write_file_over_a_directory_returns_lay_down_and_leaves_no_temp_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("session-prompt.md");
    std::fs::create_dir(&target).expect("create target dir");

    let err = write_file(&target, "prompt")
        .await
        .expect_err("a directory cannot be replaced by a file");

    assert!(
        matches!(&err, RunError::LayDown { path, .. } if *path == target),
        "{err:?}"
    );
    let mut entries: Vec<OsString> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![OsString::from("session-prompt.md")]);
}

#[test]
fn add_git_config_takes_the_next_free_slot() {
    use agent_core::config::EnvName;

    let name = |s: &str| EnvName::from_str(s).expect("env name");
    let mut env = BTreeMap::from([
        (name("GIT_CONFIG_COUNT"), "2".to_owned()),
        (name("GIT_CONFIG_KEY_0"), "commit.gpgsign".to_owned()),
        (name("GIT_CONFIG_VALUE_0"), "false".to_owned()),
        (name("GIT_CONFIG_KEY_1"), "core.hooksPath".to_owned()),
        (name("GIT_CONFIG_VALUE_1"), "/tmp/hooks".to_owned()),
    ]);

    super::add_git_config(&mut env, "maintenance.auto", "false").expect("append to slot 2");

    assert_eq!(env.get(&name("GIT_CONFIG_COUNT")).map(String::as_str), Some("3"));
    assert_eq!(
        env.get(&name("GIT_CONFIG_KEY_0")).map(String::as_str),
        Some("commit.gpgsign")
    );
    assert_eq!(env.get(&name("GIT_CONFIG_VALUE_0")).map(String::as_str), Some("false"));
    assert_eq!(
        env.get(&name("GIT_CONFIG_KEY_1")).map(String::as_str),
        Some("core.hooksPath")
    );
    assert_eq!(
        env.get(&name("GIT_CONFIG_VALUE_1")).map(String::as_str),
        Some("/tmp/hooks")
    );
    assert_eq!(
        env.get(&name("GIT_CONFIG_KEY_2")).map(String::as_str),
        Some("maintenance.auto")
    );
    assert_eq!(env.get(&name("GIT_CONFIG_VALUE_2")).map(String::as_str), Some("false"));
}

#[test]
fn add_git_config_starts_at_zero_without_a_count() {
    use agent_core::config::EnvName;

    let name = |s: &str| EnvName::from_str(s).expect("env name");
    let mut env = BTreeMap::new();

    super::add_git_config(&mut env, "maintenance.auto", "false").expect("append to slot 0");

    assert_eq!(env.get(&name("GIT_CONFIG_COUNT")).map(String::as_str), Some("1"));
    assert_eq!(
        env.get(&name("GIT_CONFIG_KEY_0")).map(String::as_str),
        Some("maintenance.auto")
    );
    assert_eq!(env.get(&name("GIT_CONFIG_VALUE_0")).map(String::as_str), Some("false"));
}

#[test]
fn add_git_config_refuses_a_full_table_or_a_bad_count() {
    use agent_core::config::EnvName;

    let name = |s: &str| EnvName::from_str(s).expect("env name");
    for bad_count in ["8", "x"] {
        let mut env = BTreeMap::from([
            (name("GIT_CONFIG_COUNT"), bad_count.to_owned()),
            (name("GIT_CONFIG_KEY_0"), "commit.gpgsign".to_owned()),
            (name("GIT_CONFIG_VALUE_0"), "false".to_owned()),
        ]);
        let before = env.clone();

        let err = super::add_git_config(&mut env, "maintenance.auto", "false")
            .expect_err("full table or non-numeric count must fail");

        assert!(
            matches!(&err, RunError::GitConfigSlots { count } if count == bad_count),
            "unexpected error for count {bad_count:?}: {err:?}"
        );
        assert_eq!(env, before, "env must remain unchanged on error for {bad_count:?}");
    }
}

#[test]
fn add_git_config_fills_the_fifth_slot_when_four_are_used() {
    use agent_core::config::EnvName;

    let name = |s: &str| EnvName::from_str(s).expect("env name");
    let mut env = BTreeMap::from([
        (name("GIT_CONFIG_COUNT"), "4".to_owned()),
        (name("GIT_CONFIG_KEY_0"), "commit.gpgsign".to_owned()),
        (name("GIT_CONFIG_VALUE_0"), "true".to_owned()),
        (name("GIT_CONFIG_KEY_1"), "gpg.format".to_owned()),
        (name("GIT_CONFIG_VALUE_1"), "ssh".to_owned()),
        (name("GIT_CONFIG_KEY_2"), "user.signingkey".to_owned()),
        (name("GIT_CONFIG_VALUE_2"), "/home/dev/.ssh/signing".to_owned()),
        (name("GIT_CONFIG_KEY_3"), "core.hooksPath".to_owned()),
        (name("GIT_CONFIG_VALUE_3"), "/tmp/hooks".to_owned()),
    ]);

    super::add_git_config(&mut env, "maintenance.auto", "false").expect("append to fifth slot");

    assert_eq!(env.get(&name("GIT_CONFIG_COUNT")).map(String::as_str), Some("5"));
    assert_eq!(
        env.get(&name("GIT_CONFIG_KEY_4")).map(String::as_str),
        Some("maintenance.auto")
    );
    assert_eq!(env.get(&name("GIT_CONFIG_VALUE_4")).map(String::as_str), Some("false"));
    assert_eq!(
        env.get(&name("GIT_CONFIG_KEY_3")).map(String::as_str),
        Some("core.hooksPath")
    );
}

mod sandbox_prepare_tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::ids::{AgentName, BranchName, RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_core::sandbox::TeammatePlaces;
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, SubscriberExt};

    use crate::clock::SharedClock;
    use crate::git::CommitIdentity;
    use crate::harness_prompts::HarnessPrompts;
    use crate::process::Supervisor;
    use crate::run::launch::prepare;
    use crate::run::{EngineParts, RunError, RunJob, RunTimings, SandboxRunContext};
    use crate::sandbox::{KernelSupport, LandlockCapabilities, SandboxUnavailableError, SupportedScopes};
    use crate::store::{Home, StateStore};

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("utf8 path")).expect("absolute path")
    }

    /// A temporary directory outside `/tmp` and `TMPDIR`: the sandbox grants those writable,
    /// and a writable place must not contain the `AGENTS_HOME` the overlap check protects.
    fn outside_tmp_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("launch-test-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("tempdir outside the temporary directory")
    }

    fn full_kernel() -> KernelSupport {
        KernelSupport::Landlock(LandlockCapabilities {
            fs_write: true,
            fs_read: true,
            ioctl_dev: true,
            scopes: SupportedScopes {
                signals: true,
                abstract_sockets: true,
                unix_paths: true,
            },
        })
    }

    async fn setup_parts(
        home_root: &Path,
        worktree_dir: &Path,
        fake_home: &Path,
        extra_toml: &str,
    ) -> (EngineParts, RunJob, SandboxRunContext) {
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(worktree_dir)
            .status()
            .expect("git init");
        assert!(status.success(), "git init failed");

        let home = Home::new(&abs(home_root));
        let store = Arc::new(StateStore::open(home).await.expect("open store"));
        // A sandboxed claude run needs CLAUDE_CONFIG_DIR in its account (item 4.1), never in the global environment:
        // the account points it into the fake home, never at ~/.claude.
        let config_toml = format!(
            "[agents.claude-1]\ncli = \"claude\"\naccount = \"fixture\"\n[accounts.fixture]\nowner = \"claude\"\n[accounts.fixture.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n{extra_toml}",
            fake_home.join(".claude-agent").display()
        );
        let config = Config::from_toml_str(&config_toml).expect("parse config");
        let secrets_toml = format!("[agent_env]\nHOME = \"{}\"\n", fake_home.display());
        let secrets = Secrets::parse(&secrets_toml, 0o600).expect("parse secrets");
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .expect("load prompts");

        let parts = EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(secrets),
            supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nonzero")),
            clock: SharedClock::new(crate::clock::SystemClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/opt/agent/bin")),
        };
        let job = RunJob {
            task: TaskId::from_str("task-20261209-100000-a1b2").expect("task id"),
            run: RunId::from_str("run-20261209-100000-r1r2").expect("run id"),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::from_str("sess-1").expect("session"),
            },
            prompt: "hello".to_owned(),
            working_dir: abs(worktree_dir),
            identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };
        let ctx = SandboxRunContext {
            agent: AgentName::from_str("claude-1").expect("agent"),
            teammate_places: Vec::new(),
            repo_checkout: None,
            base_branch: None,
        };
        (parts, job, ctx)
    }

    #[tokio::test]
    async fn prepare_leaves_process_spec_unchanged_when_sandbox_is_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let expected = super::super::prepare_unsandboxed(&parts, &job, None)
            .await
            .expect("unsandboxed launch")
            .process;
        let launch = prepare(&parts, &job, None, Some(&ctx), Some(KernelSupport::NoLandlock))
            .await
            .expect("mode off succeeds even without Landlock");

        assert_eq!(launch.process.program.as_path(), Path::new("/usr/bin/true"));
        assert_eq!(launch.process.program, expected.program);
        assert_eq!(launch.process.args, expected.args);
        assert_eq!(launch.process.env, expected.env);
        assert_eq!(launch.process.working_dir, expected.working_dir);
        assert_eq!(launch.process.stdout_file, expected.stdout_file);
        assert_eq!(launch.process.stderr_file, expected.stderr_file);
        assert!(!launch.process.args.iter().any(|arg| arg == "sandbox-exec"));
        assert!(!parts.store.home().sandbox_rules_file(&job.task).exists());
        assert!(!parts.store.home().sandbox_status_file(&job.task).exists());
    }

    #[tokio::test]
    async fn prepare_wraps_cli_and_writes_rules_and_status_in_writes_mode() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        let launch = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");

        assert_eq!(launch.process.program.as_path(), Path::new("/opt/agent/bin/agent"));
        let rules_file = parts.store.home().sandbox_rules_file(&job.task);
        assert!(rules_file.exists(), "sandbox-rules.json must be written");
        assert_eq!(
            &launch.process.args[..5],
            &[
                "sandbox-exec",
                "--rules",
                rules_file.to_str().expect("utf8"),
                "--",
                "/usr/bin/true",
            ]
        );
        let rules_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&rules_file).expect("read rules")).expect("json");
        assert_eq!(rules_json["version"], 1);
        assert!(rules_json["readable"].is_null());

        let status = std::fs::read_to_string(parts.store.home().sandbox_status_file(&job.task)).expect("status");
        assert_eq!(status.trim(), "sandbox: writes (files, signals, abstract_sockets)");
    }

    /// Runs `git` with the given arguments in `dir` and returns its trimmed standard output.
    fn git_out(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("utf8 git output")
            .trim()
            .to_owned()
    }

    #[tokio::test]
    async fn a_sandboxed_start_fetches_the_branch_and_creates_the_agents_branch_directories() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let origin = dir.path().join("origin.git");
        let worktree = dir.path().join("wt");
        let other = dir.path().join("other");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &other, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let identity = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
        let origin_str = origin.to_str().expect("utf8");
        git_out(
            dir.path(),
            &["init", "--quiet", "--bare", "--initial-branch=master", origin_str],
        );
        git_out(&worktree, &["init", "--quiet", "--initial-branch=master"]);
        git_out(
            &worktree,
            &identity
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "first"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        git_out(&worktree, &["remote", "add", "origin", origin_str]);
        git_out(&worktree, &["push", "--quiet", "origin", "master"]);
        git_out(
            dir.path(),
            &["clone", "--quiet", origin_str, other.to_str().expect("utf8")],
        );
        git_out(
            &other,
            &identity
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "second"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        git_out(&other, &["push", "--quiet", "origin", "master"]);
        let remote_tip = git_out(&origin, &["rev-parse", "refs/heads/master"]);

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");

        assert_eq!(
            git_out(&worktree, &["rev-parse", "refs/remotes/origin/master"]),
            remote_tip
        );
        for root in ["refs/heads/agents", "logs/refs/heads/agents"] {
            let path = worktree.join(".git").join(root).join(ctx.agent.as_str());
            assert!(path.is_dir(), "{} must exist before the start", path.display());
        }
    }

    /// The branch a run of a task works on.
    const RUN_BRANCH: &str = "agents/claude-1/task-20261209-100000-a1b2-1.1";

    /// The name of the event, empty when the record carries none.
    fn event_name(event: &Logged) -> &str {
        event.fields.get("event").map_or("", String::as_str)
    }

    /// The git operation the event names, empty when it names none.
    fn operation_name(event: &Logged) -> &str {
        event.fields.get("operation").map_or("", String::as_str)
    }

    /// One logged event: its level and its fields.
    #[derive(Debug, Clone)]
    struct Logged {
        /// The level of the event.
        level: tracing::Level,
        /// The fields of the event, `message`, `event` and `operation` among them.
        fields: BTreeMap<String, String>,
    }

    impl Logged {
        /// The message of the event, empty when it carries none.
        fn message(&self) -> &str {
            self.fields.get("message").map_or("", String::as_str)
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

    /// Collects the events logged while a run is prepared, as `run/refusals/tests.rs` records them.
    #[derive(Debug, Clone, Default)]
    struct Recorder {
        /// Every event the layer has seen, in order.
        events: Arc<Mutex<Vec<Logged>>>,
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Recorder {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            let mut logged = Logged {
                level: *event.metadata().level(),
                fields: BTreeMap::new(),
            };
            event.record(&mut logged);
            self.events.lock().expect("lock the events").push(logged);
        }
    }

    /// Prepares the run of `job` in the sandbox and returns the events it logged.
    async fn prepare_logging(parts: &EngineParts, job: &RunJob, ctx: &SandboxRunContext) -> Vec<Logged> {
        let recorder = Recorder::default();
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(recorder.clone()));
        tracing::instrument::WithSubscriber::with_subscriber(
            prepare(parts, job, None, Some(ctx), Some(full_kernel())),
            dispatch,
        )
        .await
        .expect("writes mode prepares");
        recorder.events.lock().expect("lock the events").clone()
    }

    /// The branch of the name.
    fn branch_name(name: &str) -> BranchName {
        BranchName::from_str(name).expect("branch name")
    }

    /// The events as one line each: their level and their message.
    fn summary(events: &[Logged]) -> String {
        events
            .iter()
            .map(|event| format!("{}: {}", event.level, event.message()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The arguments that let the fixture commit without a configured identity.
    fn identity() -> [&'static str; 4] {
        ["-c", "user.name=Test", "-c", "user.email=test@example.com"]
    }

    /// Makes a worktree with one commit on `master` and an `origin` that has `master` too.
    fn worktree_with_origin(dir: &Path, origin: &Path, worktree: &Path) {
        let origin_str = origin.to_str().expect("utf8");
        git_out(
            dir,
            &["init", "--quiet", "--bare", "--initial-branch=master", origin_str],
        );
        git_out(worktree, &["init", "--quiet", "--initial-branch=master"]);
        git_out(
            worktree,
            &identity()
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "first"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        git_out(worktree, &["remote", "add", "origin", origin_str]);
        git_out(worktree, &["push", "--quiet", "origin", "master"]);
    }

    /// Gives the worktree the run's branch, with one commit of its own.
    fn run_branch(worktree: &Path) {
        git_out(worktree, &["checkout", "--quiet", "-b", RUN_BRANCH]);
        git_out(
            worktree,
            &identity()
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "work"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
    }

    // Rule (#868): a run whose branch was never pushed to origin starts without a failed git call.
    #[tokio::test]
    async fn a_start_whose_branch_was_never_pushed_logs_no_git_failure() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let origin = dir.path().join("origin.git");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        worktree_with_origin(dir.path(), &origin, &worktree);
        run_branch(&worktree);
        let origin_tip = git_out(&origin, &["rev-parse", "refs/heads/master"]);

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        ctx.base_branch = Some(branch_name("master"));

        let events = prepare_logging(&parts, &job, &ctx).await;

        assert!(
            !events.iter().any(|event| event_name(event) == "git_call_failed"),
            "no git call may fail when the branch is not on origin:\n{}",
            summary(&events)
        );
        assert!(
            !events
                .iter()
                .any(|event| event.level == tracing::Level::WARN && event.message().contains("fetch")),
            "no warning may name a fetch when the branch is not on origin:\n{}",
            summary(&events)
        );
        assert_eq!(
            git_out(&worktree, &["rev-parse", "refs/remotes/origin/master"]),
            origin_tip,
            "the base branch is still fetched"
        );
    }

    // Rule (#868): a run whose branch is on origin fetches it: the tracking ref follows origin's tip.
    #[tokio::test]
    async fn a_start_whose_branch_is_on_origin_fetches_it() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let origin = dir.path().join("origin.git");
        let worktree = dir.path().join("wt");
        let other = dir.path().join("other");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &other, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        worktree_with_origin(dir.path(), &origin, &worktree);
        run_branch(&worktree);
        git_out(&worktree, &["push", "--quiet", "origin", RUN_BRANCH]);
        // Another clone pushes a commit of its own: origin's branch is ahead of the tracking ref here.
        git_out(
            dir.path(),
            &[
                "clone",
                "--quiet",
                origin.to_str().expect("utf8"),
                other.to_str().expect("utf8"),
            ],
        );
        git_out(&other, &["checkout", "--quiet", RUN_BRANCH]);
        git_out(
            &other,
            &identity()
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "second"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        git_out(&other, &["push", "--quiet", "origin", RUN_BRANCH]);
        let origin_tip = git_out(&origin, &["rev-parse", &format!("refs/heads/{RUN_BRANCH}")]);
        assert_ne!(
            git_out(&worktree, &["rev-parse", &format!("refs/remotes/origin/{RUN_BRANCH}")]),
            origin_tip,
            "the tracking ref must be behind origin before the start"
        );

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        ctx.base_branch = Some(branch_name("master"));

        prepare_logging(&parts, &job, &ctx).await;

        assert_eq!(
            git_out(&worktree, &["rev-parse", &format!("refs/remotes/origin/{RUN_BRANCH}")]),
            origin_tip,
            "the branch that is on origin is fetched"
        );
    }

    // Rule (#868): a repository without origin still logs the failure of the fetch.
    #[tokio::test]
    async fn a_start_without_origin_still_warns() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        git_out(&worktree, &["init", "--quiet", "--initial-branch=master"]);
        git_out(
            &worktree,
            &identity()
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "first"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        git_out(&worktree, &["checkout", "--quiet", "-b", RUN_BRANCH]);

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        ctx.base_branch = Some(branch_name("master"));

        let events = prepare_logging(&parts, &job, &ctx).await;

        assert!(
            events
                .iter()
                .any(|event| event_name(event) == "git_call_failed" && operation_name(event) == "fetch"),
            "the failed fetch of the base branch must be logged:\n{}",
            summary(&events)
        );
    }

    // Rule (#868): a repository without origin warns once for the run's branch: the fetch of that branch failed.
    #[tokio::test]
    async fn a_start_without_origin_warns_once_for_the_run_branch() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        git_out(&worktree, &["init", "--quiet", "--initial-branch=master"]);
        git_out(
            &worktree,
            &identity()
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", "first"].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        git_out(&worktree, &["checkout", "--quiet", "-b", RUN_BRANCH]);

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        ctx.base_branch = Some(branch_name("master"));

        let events = prepare_logging(&parts, &job, &ctx).await;

        let warnings = events
            .iter()
            .filter(|event| {
                event.level == tracing::Level::WARN
                    && event.fields.get("branch").map(String::as_str) == Some(RUN_BRANCH)
                    && event.message() == "fetch before a sandboxed start failed"
            })
            .count();
        assert_eq!(
            warnings,
            1,
            "the failed fetch of the run's branch must be warned once:\n{}",
            summary(&events)
        );
    }

    // Rule (#868): a branch that origin does not have is noted once, as a debug record of the run's branch.
    #[tokio::test]
    async fn a_start_whose_branch_is_not_on_origin_notes_the_absence_once() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let origin = dir.path().join("origin.git");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        worktree_with_origin(dir.path(), &origin, &worktree);
        run_branch(&worktree);

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        ctx.base_branch = Some(branch_name("master"));

        let events = prepare_logging(&parts, &job, &ctx).await;

        let notes = events
            .iter()
            .filter(|event| {
                event.level == tracing::Level::DEBUG
                    && event.fields.get("branch").map(String::as_str) == Some(RUN_BRANCH)
                    && event.message() == "branch is not on origin yet"
            })
            .count();
        assert_eq!(
            notes,
            1,
            "the branch that origin does not have must be noted once:\n{}",
            summary(&events)
        );
    }

    #[tokio::test]
    async fn a_sandboxed_start_makes_a_keep_directory_in_each_branch_directory() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        git_out(
            &worktree,
            &[
                "symbolic-ref",
                "HEAD",
                "refs/heads/agents/second-codex/task-20261209-100000-a1b2-1.1",
            ],
        );

        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");

        for root in ["refs/heads/agents", "logs/refs/heads/agents"] {
            for agent in [ctx.agent.as_str(), "second-codex"] {
                let keep = worktree.join(".git").join(root).join(agent).join(".keep");
                assert!(keep.is_dir(), "{} must be a directory", keep.display());
                assert_eq!(
                    std::fs::read_dir(&keep).expect("read keep directory").count(),
                    0,
                    "{} must be empty",
                    keep.display()
                );
            }
        }
    }

    #[tokio::test]
    async fn the_branch_directory_keeps_its_inode_when_its_last_branch_goes() {
        use std::os::unix::fs::MetadataExt;

        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");
        git_out(&worktree, &["branch", "-M", "master"]);
        git_out(
            &worktree,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "--quiet",
                "-m",
                "first",
            ],
        );
        let branch = format!("agents/{}/t1", ctx.agent.as_str());
        git_out(&worktree, &["branch", &branch]);
        let refs_dir = worktree.join(".git").join("refs/heads/agents").join(ctx.agent.as_str());
        let logs_dir = worktree
            .join(".git")
            .join("logs/refs/heads/agents")
            .join(ctx.agent.as_str());
        let refs_inode = std::fs::metadata(&refs_dir).expect("refs directory metadata").ino();
        let logs_inode = std::fs::metadata(&logs_dir).expect("logs directory metadata").ino();

        git_out(&worktree, &["branch", "-D", &branch]);
        git_out(&worktree, &["pack-refs", "--all", "--prune"]);
        git_out(&worktree, &["reflog", "expire", "--all", "--expire=now"]);

        assert!(refs_dir.exists(), "{} must still exist", refs_dir.display());
        assert!(logs_dir.exists(), "{} must still exist", logs_dir.display());
        assert_eq!(
            std::fs::metadata(&refs_dir).expect("refs directory metadata").ino(),
            refs_inode,
            "{} must keep its inode",
            refs_dir.display()
        );
        assert_eq!(
            std::fs::metadata(&logs_dir).expect("logs directory metadata").ino(),
            logs_inode,
            "{} must keep its inode",
            logs_dir.display()
        );
    }

    #[tokio::test]
    async fn a_keep_file_is_not_a_ref() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");
        git_out(&worktree, &["branch", "-M", "master"]);
        git_out(
            &worktree,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "--quiet",
                "-m",
                "first",
            ],
        );
        let branch = format!("agents/{}/t1", ctx.agent.as_str());
        git_out(&worktree, &["branch", &branch]);
        let keep = worktree
            .join(".git")
            .join("refs/heads/agents")
            .join(ctx.agent.as_str())
            .join(".keep");

        assert!(keep.is_dir(), "{} must be a directory", keep.display());
        assert_eq!(
            git_out(
                &worktree,
                &["for-each-ref", "--format=%(refname:short)", "refs/heads/agents"]
            ),
            branch
        );
        assert_eq!(git_out(&worktree, &["branch", "--list", "agents/*"]), branch);
        // Isolate .keep validation from the separately tested packed-refs symlink (#760).
        let packed = worktree.join(".git/packed-refs");
        assert_eq!(
            std::fs::read_link(&packed).expect("prepared packed-refs symlink"),
            std::path::Path::new("packed-refs.d/packed-refs")
        );
        assert!(!worktree.join(".git/packed-refs.d/packed-refs").exists());
        std::fs::remove_file(&packed).expect("remove fixture symlink");
        std::fs::write(&packed, b"# pack-refs with: peeled fully-peeled sorted\n")
            .expect("write regular fixture packed-refs");
        git_out(&worktree, &["fsck", "--no-progress"]);
        git_out(&worktree, &["refs", "verify"]);
    }

    #[tokio::test]
    async fn a_second_prepare_keeps_the_keep_directory() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("first writes mode prepares");
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("second writes mode prepares");

        for root in ["refs/heads/agents", "logs/refs/heads/agents"] {
            let keep = worktree.join(".git").join(root).join(ctx.agent.as_str()).join(".keep");
            assert!(keep.is_dir(), "{} must be a directory", keep.display());
            assert_eq!(
                std::fs::read_dir(&keep).expect("read keep directory").count(),
                0,
                "{} must be empty",
                keep.display()
            );
        }
    }

    #[tokio::test]
    async fn a_sandboxed_start_fetches_the_base_branch_the_context_names() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let origin = dir.path().join("origin.git");
        let worktree = dir.path().join("wt");
        let other = dir.path().join("other");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &other, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let identity = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
        let commit = |message: &str| -> Vec<String> {
            identity
                .iter()
                .chain(["commit", "--allow-empty", "--quiet", "-m", message].iter())
                .map(|arg| (*arg).to_owned())
                .collect()
        };
        let origin_str = origin.to_str().expect("utf8");
        git_out(
            dir.path(),
            &["init", "--quiet", "--bare", "--initial-branch=master", origin_str],
        );
        // The worktree is on `feature`, which origin does not have: only the base can bring `origin/master`.
        git_out(&worktree, &["init", "--quiet", "--initial-branch=feature"]);
        let first = commit("first");
        let first: Vec<&str> = first.iter().map(String::as_str).collect();
        git_out(&worktree, &first);
        git_out(&worktree, &["remote", "add", "origin", origin_str]);
        git_out(&worktree, &["push", "--quiet", "origin", "feature:master"]);
        git_out(
            dir.path(),
            &["clone", "--quiet", origin_str, other.to_str().expect("utf8")],
        );
        let second = commit("second");
        let second: Vec<&str> = second.iter().map(String::as_str).collect();
        git_out(&other, &second);
        git_out(&other, &["push", "--quiet", "origin", "master"]);
        let remote_tip = git_out(&origin, &["rev-parse", "refs/heads/master"]);

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        ctx.base_branch = Some(agent_core::ids::BranchName::from_str("master").expect("branch"));
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");

        assert_eq!(
            git_out(&worktree, &["rev-parse", "refs/remotes/origin/master"]),
            remote_tip,
            "the base named by the context must be fetched before the start"
        );
    }

    #[tokio::test]
    async fn a_sandboxed_start_refuses_a_branch_directory_that_is_a_file() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        let refs_dir = worktree.join(".git").join("refs").join("heads").join("agents");
        std::fs::create_dir_all(&refs_dir).expect("refs dir");
        std::fs::write(
            refs_dir.join(ctx.agent.as_str()),
            "a file where the agent's directory goes",
        )
        .expect("file");

        let result = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await;

        assert!(
            matches!(&result, Err(RunError::SandboxRefDir { task, path, .. })
                if *task == job.task && path.ends_with(Path::new("refs/heads/agents/claude-1"))),
            "a file in place of the agent's branch directory must refuse the start with SandboxRefDir"
        );
    }

    #[tokio::test]
    async fn a_sandboxed_start_refuses_a_head_that_names_no_valid_branch() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        std::fs::write(worktree.join(".git").join("HEAD"), "ref: refs/heads/a..b\n").expect("HEAD");

        let result = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await;

        assert!(
            matches!(&result, Err(RunError::SandboxBranch { task, .. }) if *task == job.task),
            "a HEAD that names no valid branch must refuse the start with SandboxBranch"
        );
    }

    #[test]
    fn a_sandboxed_start_fetches_the_base_and_the_branch_once_each() {
        use agent_core::ids::BranchName;
        let main = BranchName::from_str("main").expect("branch");
        let feature = BranchName::from_str("feature").expect("branch");
        let fetch_targets = super::super::sandbox::fetch_targets;

        assert_eq!(
            fetch_targets(Some(&main), Some(main.clone())),
            vec![main.clone()],
            "a run on the base fetches the base once"
        );
        assert_eq!(
            fetch_targets(Some(&main), Some(feature.clone())),
            vec![main.clone(), feature.clone()],
            "the base and the run's branch are both fetched"
        );
        assert_eq!(fetch_targets(None, Some(feature.clone())), vec![feature.clone()]);
        assert_eq!(fetch_targets(Some(&main), None), vec![main.clone()]);
        assert_eq!(fetch_targets(None, None), Vec::<BranchName>::new());
    }

    #[tokio::test]
    async fn prepare_wraps_cli_with_teammates_in_full_mode() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        let mate_task_dir = home_root.join("tasks/task-20261209-100000-m1m2");
        let mate_wt = dir.path().join("mate-wt");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        std::fs::create_dir_all(&mate_task_dir).expect("mate task");
        std::fs::create_dir_all(&mate_wt).expect("mate wt");
        std::fs::write(mate_task_dir.join("split-proposal-1.json"), "{}").expect("mate proposal");

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        ctx.teammate_places.push(TeammatePlaces {
            task_dir: abs(&mate_task_dir),
            worktree: Some(abs(&mate_wt)),
        });

        let launch = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("full mode prepares");

        assert_eq!(launch.process.program.as_path(), Path::new("/opt/agent/bin/agent"));
        let rules_file = parts.store.home().sandbox_rules_file(&job.task);
        let rules_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&rules_file).expect("read rules")).expect("json");
        let readable = rules_json["readable"].as_array().expect("readable list in full mode");
        assert!(
            readable
                .iter()
                .any(|v| v.as_str() == mate_task_dir.join("split-proposal-1.json").to_str())
        );
        assert!(readable.iter().any(|v| v.as_str() == mate_wt.to_str()));
        assert!(!readable.iter().any(|v| {
            v.as_str()
                .is_some_and(|grant| mate_task_dir.join("tmp").starts_with(grant))
        }));
        let writable = rules_json["writable"].as_array().expect("writable list");
        assert!(!writable.iter().any(|v| v.as_str() == mate_task_dir.to_str()));

        let status = std::fs::read_to_string(parts.store.home().sandbox_status_file(&job.task)).expect("status");
        assert_eq!(
            status.trim(),
            "sandbox: full (files, signals, abstract_sockets, unix_paths)"
        );
    }

    #[tokio::test]
    async fn prepare_grants_a_teammates_entries_in_full_mode_and_never_its_tmp_or_cache() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        let mate_task_dir = home_root.join("tasks/task-20261209-100000-m1m2");
        let quiet_task_dir = home_root.join("tasks/task-20261209-100000-q1q2");
        let mate_wt = dir.path().join("mate-wt");
        let outside = dir.path().join("outside-secret");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        std::fs::create_dir_all(mate_task_dir.join("tmp")).expect("mate tmp");
        std::fs::create_dir_all(mate_task_dir.join("cache/serena")).expect("mate serena");
        std::fs::create_dir_all(&quiet_task_dir).expect("quiet task");
        std::fs::create_dir_all(&mate_wt).expect("mate wt");
        std::fs::write(mate_task_dir.join("split-proposal-1.json"), "{}").expect("proposal");
        std::fs::write(mate_task_dir.join("tmp/x"), "another task's temporary file").expect("tmp file");
        std::fs::write(
            mate_task_dir.join("cache/serena/serena_config.yml"),
            "another task's Serena",
        )
        .expect("serena file");
        std::fs::write(quiet_task_dir.join("prompt.md"), "no private directories").expect("prompt");
        std::fs::write(&outside, "outside the task").expect("outside");
        std::os::unix::fs::symlink(&outside, mate_task_dir.join("link")).expect("symlink");

        let (parts, job, mut ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        ctx.teammate_places.push(TeammatePlaces {
            task_dir: abs(&mate_task_dir),
            worktree: Some(abs(&mate_wt)),
        });
        ctx.teammate_places.push(TeammatePlaces {
            task_dir: abs(&quiet_task_dir),
            worktree: None,
        });

        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("full mode prepares");

        let rules_file = parts.store.home().sandbox_rules_file(&job.task);
        let rules_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&rules_file).expect("read rules")).expect("json");
        let readable = rules_json["readable"].as_array().expect("readable list in full mode");
        let granted = |path: &Path| readable.iter().any(|v| v.as_str() == path.to_str());
        let covered = |path: &Path| {
            readable
                .iter()
                .any(|v| v.as_str().is_some_and(|grant| path.starts_with(grant)))
        };
        assert!(granted(&mate_task_dir.join("split-proposal-1.json")));
        assert!(granted(&quiet_task_dir.join("prompt.md")));
        assert!(granted(&mate_wt));
        assert!(!covered(&mate_task_dir.join("tmp/x")));
        assert!(!covered(&mate_task_dir.join("cache/serena/serena_config.yml")));
        assert!(!covered(&mate_task_dir.join("link")));
        assert!(!covered(&outside));
    }

    #[tokio::test]
    async fn prepare_keeps_the_bus_directory_out_of_writes_and_full_and_connects_only_the_relay() {
        let cases = [
            ("writes", None),
            ("writes", Some("sockets/bus.sock")),
            ("full", None),
            ("full", Some("sockets/bus.sock")),
        ];
        for (mode, socket) in cases {
            let dir = outside_tmp_dir();
            let home_root = dir.path().join("agents-home");
            let worktree = dir.path().join("wt");
            let fake_home = dir.path().join("home");
            std::fs::create_dir_all(&worktree).expect("wt");
            std::fs::create_dir_all(&fake_home).expect("home");

            let (parts, mut job, ctx) = setup_parts(
                &home_root,
                &worktree,
                &fake_home,
                &format!("[sandbox]\nmode = \"{mode}\"\n"),
            )
            .await;
            let socket_path = socket.map(|name| home_root.join(name));
            if let Some(path) = &socket_path {
                let words = vec![
                    "/opt/agent/bin/agent".to_owned(),
                    "_bus-relay".to_owned(),
                    path.to_str().expect("utf8").to_owned(),
                ];
                job.mcp_servers.insert(
                    agent_core::cli::McpServerKind::Agentbus,
                    agent_core::config::CommandLine::try_from(words).expect("relay command line"),
                );
            }
            prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
                .await
                .unwrap_or_else(|error| panic!("{mode} mode prepares: {error:?}"));

            let rules_file = parts.store.home().sandbox_rules_file(&job.task);
            let rules_json: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&rules_file).expect("read rules")).expect("json");
            let bus_dir = home_root.join("bus");
            let listed = |list: &serde_json::Value| {
                list.as_array()
                    .expect("a list of paths")
                    .iter()
                    .any(|v| v.as_str() == bus_dir.to_str())
            };
            assert!(
                !listed(&rules_json["writable"]),
                "{mode}: the bus directory is writable"
            );
            if mode == "full" {
                assert!(
                    !listed(&rules_json["readable"]),
                    "{mode}: the bus directory is readable"
                );
            }
            let expected = socket_path
                .as_ref()
                .map_or_else(Vec::new, |path| vec![path.to_str().expect("utf8").to_owned()]);
            let connectable: Vec<String> = rules_json
                .get("connectable")
                .and_then(serde_json::Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            assert_eq!(connectable, expected, "{mode}: the connect-only places");
        }
    }

    #[tokio::test]
    async fn prepare_refuses_sandboxed_run_when_kernel_lacks_landlock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        let Err(err) = prepare(&parts, &job, None, Some(&ctx), Some(KernelSupport::NoLandlock)).await else {
            panic!("missing Landlock must refuse sandboxed run");
        };

        assert!(
            matches!(
                &err,
                RunError::SandboxUnavailable {
                    task,
                    agent,
                    source: SandboxUnavailableError::NoLandlock,
                } if *task == job.task && agent == "claude-1"
            ),
            "{err:?}"
        );
        assert!(!parts.store.home().sandbox_status_file(&job.task).exists());
    }

    #[tokio::test]
    async fn prepare_refuses_run_without_relay_when_writable_place_reaches_agents_home() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        // The place is a symlink to the directory that holds AGENTS_HOME: lexically it does not contain it,
        // so only the canonical comparison of the hosted bus inputs sees the overlap.
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(dir.path(), &alias).expect("alias to the directory of AGENTS_HOME");
        let config = format!(
            "[sandbox]\nmode = \"writes\"\nextra_writable = [\"{}\"]\n",
            alias.display()
        );

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, &config).await;
        assert!(job.mcp_servers.is_empty(), "the run has no relay");
        let Err(err) = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await else {
            panic!("a writable ancestor of AGENTS_HOME must refuse the run without a relay");
        };

        let RunError::LayDown { source, .. } = &err else {
            panic!("expected the overlap refusal, got {err:?}");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            source
                .to_string()
                .starts_with("hosted bus inputs overlap writable place"),
            "{source}"
        );
        assert!(!parts.store.home().sandbox_rules_file(&job.task).exists());
    }

    #[tokio::test]
    async fn prepare_clears_stale_sandbox_files_when_switching_to_off_or_unavailable() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("full mode prepares");
        assert!(parts.store.home().sandbox_status_file(&job.task).exists());
        assert!(parts.store.home().sandbox_rules_file(&job.task).exists());

        let full_config = Arc::clone(&parts.config);
        parts.config = Arc::new(
            Config::from_toml_str(
                "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n",
            )
            .expect("off config"),
        );
        let launch_off = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("off mode prepares");
        assert_eq!(launch_off.process.program.as_path(), Path::new("/usr/bin/true"));
        assert!(
            !parts.store.home().sandbox_status_file(&job.task).exists(),
            "switching to off must clear stale sandbox-status"
        );
        assert!(
            !parts.store.home().sandbox_rules_file(&job.task).exists(),
            "switching to off must clear stale sandbox-rules.json"
        );

        parts.config = full_config;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("full mode prepares again");
        let Err(err) = prepare(&parts, &job, None, Some(&ctx), Some(KernelSupport::NoLandlock)).await else {
            panic!("NoLandlock must fail");
        };
        assert!(matches!(err, RunError::SandboxUnavailable { .. }), "{err:?}");
        assert!(
            !parts.store.home().sandbox_status_file(&job.task).exists(),
            "SandboxUnavailable must clear stale sandbox-status"
        );
        assert!(
            !parts.store.home().sandbox_rules_file(&job.task).exists(),
            "SandboxUnavailable must clear stale sandbox-rules.json"
        );
    }

    #[tokio::test]
    async fn prepare_in_off_mode_succeeds_before_resolving_context() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (parts, job, _ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let mut spec = prepare(&parts, &job, None, None, Some(KernelSupport::NoLandlock))
            .await
            .expect("baseline off launch")
            .process;
        let before_args = spec.args.clone();
        let before_env = spec.env.clone();
        std::fs::write(parts.store.home().state_file(), "{not valid json").expect("corrupt state.json");

        super::super::sandbox::apply_sandbox(&parts, &job, None, Some(KernelSupport::NoLandlock), &mut spec)
            .await
            .expect("off mode must return before resolve_context loads state.json");
        assert_eq!(spec.program.as_path(), Path::new("/usr/bin/true"));
        assert_eq!(spec.args, before_args);
        assert_eq!(spec.env, before_env);
    }

    #[tokio::test]
    async fn prepare_derives_cli_paths_from_effective_agent_env_with_account_precedence() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        let env_claude_dir = dir.path().join("env-claude-config");
        let acct_claude_dir = dir.path().join("acct-claude-config");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        std::fs::create_dir_all(&env_claude_dir).expect("env dir");
        std::fs::create_dir_all(&acct_claude_dir).expect("acct dir");

        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        let secrets = Secrets::parse(
            &format!(
                "[agent_env]\nHOME = \"{}\"\nCLAUDE_CONFIG_DIR = \"{}\"\n",
                fake_home.display(),
                env_claude_dir.display()
            ),
            0o600,
        )
        .expect("secrets");
        parts.secrets = Arc::new(secrets);

        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares with agent_env CLAUDE_CONFIG_DIR");
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        let writable: Vec<&str> = rules["writable"]
            .as_array()
            .expect("writable array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(
            writable.contains(&fake_home.join(".claude-agent").to_str().expect("utf8")),
            "expected the account CLAUDE_CONFIG_DIR in writable: {writable:?}"
        );
        assert!(
            !writable.contains(&env_claude_dir.to_str().expect("utf8")),
            "the global agent_env CLAUDE_CONFIG_DIR must not be granted when the account sets one: {writable:?}"
        );

        parts.config = Arc::new(
            Config::from_toml_str(&format!(
                "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"alt\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n[accounts.alt]\nowner = \"claude\"\n[accounts.alt.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n",
                acct_claude_dir.display()
            ))
            .expect("account config"),
        );
        let account_name: agent_core::config::AccountName = "alt".parse().expect("account");
        prepare(&parts, &job, Some(&account_name), Some(&ctx), Some(full_kernel()))
            .await
            .expect("account CLAUDE_CONFIG_DIR overrides agent_env");
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        let writable: Vec<&str> = rules["writable"]
            .as_array()
            .expect("writable array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(
            writable.contains(&acct_claude_dir.to_str().expect("utf8")),
            "expected account CLAUDE_CONFIG_DIR in writable: {writable:?}"
        );
        assert!(
            !writable.contains(&env_claude_dir.to_str().expect("utf8")),
            "account CLAUDE_CONFIG_DIR must override agent_env: {writable:?}"
        );
    }

    #[tokio::test]
    async fn prepare_creates_missing_cli_state_paths_without_granting_home() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("fresh-home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        assert!(!fake_home.join(".claude").exists());
        assert!(!fake_home.join(".claude.json").exists());

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("full mode prepares on fresh HOME");

        // Item 4.1: the CLI's state lives in CLAUDE_CONFIG_DIR, so that directory is created and the default one is not.
        assert!(
            fake_home.join(".claude-agent").is_dir(),
            "CLAUDE_CONFIG_DIR must be created"
        );
        assert!(
            !fake_home.join(".claude").exists(),
            "the default ~/.claude must not be created"
        );
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        let writable: Vec<&str> = rules["writable"]
            .as_array()
            .expect("writable array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(
            !writable.contains(&fake_home.to_str().expect("utf8")),
            "parent HOME must not be granted writable: {writable:?}"
        );
    }

    // Item 4.1: the rules of a writes launch grant the CLI's variable directory and never its default directories.
    #[tokio::test]
    async fn prepare_grants_the_cli_variable_directory_and_no_default_directory() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares with CLAUDE_CONFIG_DIR");

        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        let writable: Vec<&str> = rules["writable"]
            .as_array()
            .expect("writable array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let variable_dir = fake_home.join(".claude-agent");
        assert!(
            writable.contains(&variable_dir.to_str().expect("utf8")),
            "CLAUDE_CONFIG_DIR must be writable: {writable:?}"
        );
        for default in [".claude", ".claude.json", ".opencode"] {
            let forbidden = fake_home.join(default);
            assert!(
                !writable.contains(&forbidden.to_str().expect("utf8")),
                "the default {default} must not be writable: {writable:?}"
            );
        }
    }

    // #875: agy keeps its state in `~/.gemini` and no variable moves it: a sandboxed gemini run starts without one, its
    // rules grant that directory and name it as the run's own CLI state, and the directory exists before the start.
    #[tokio::test]
    async fn prepare_lets_a_gemini_run_write_its_fixed_home_without_a_variable() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (parts, mut job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        job.cli = CliKind::Gemini;
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("a gemini run needs no CLI variable");

        let gemini_home = fake_home.join(".gemini");
        assert!(gemini_home.is_dir(), "the gemini home is created before the start");
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        let listed = |key: &str| -> Vec<String> {
            rules[key]
                .as_array()
                .map(|paths| {
                    paths
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let gemini_text = gemini_home.to_str().expect("utf8").to_owned();
        assert!(listed("writable").contains(&gemini_text), "{rules_text}");
        assert_eq!(listed("cli_state"), vec![gemini_text], "{rules_text}");
    }

    /// The environment of a sandboxed claude run in these tests: its HOME, and the CLI variable that keeps it out of
    /// `~/.claude` (item 4.1; the start refusal is checked before the kernel probe the tests exercise).
    fn claude_run_env(fake_home: &Path) -> BTreeMap<agent_core::config::EnvName, String> {
        BTreeMap::from([
            (
                agent_core::config::EnvName::from_str("HOME").expect("env"),
                fake_home.display().to_string(),
            ),
            (
                agent_core::config::EnvName::from_str("CLAUDE_CONFIG_DIR").expect("env"),
                fake_home.join(".claude-agent").display().to_string(),
            ),
        ])
    }

    #[tokio::test]
    async fn apply_sandbox_resolves_state_when_global_off_has_per_agent_override_and_display_name() {
        use agent_core::config::Program;
        use agent_core::ids::TeamId;
        use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team};

        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (mut parts, mut job, _ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let config_toml = format!(
            "\
[sandbox]
mode = \"off\"
[agents.claude-1]
cli = \"claude\"
account = \"fixture\"
sandbox = \"full\"
[accounts.fixture]
owner = \"claude\"
[accounts.fixture.env]
CLAUDE_CONFIG_DIR = \"{}\"
[tiers]
normal = [\"claude-1\"]
[binaries]
claude = \"/usr/bin/true\"
",
            fake_home.join(".claude-agent").display()
        );
        parts.config = Arc::new(Config::from_toml_str(&config_toml).expect("parse config"));
        job.identity = CommitIdentity::new(
            "claude-1 (team-agents)".to_owned(),
            "claude-1@example.com".to_owned(),
            None,
        );

        let member = Member::new(
            job.task.clone(),
            Participant::Normal(AgentName::from_str("claude-1").expect("agent")),
        );
        let mut state = State::new();
        state
            .insert_team(Team::new(
                TeamId::from_str("team-20261209-100000-a1b2").expect("team"),
                "example".parse().expect("repo"),
                "2026-12-09T10:00:00Z".parse().expect("ts"),
                MergeMode::Autopilot,
                TaskListText::new("Build.\n\n1. Feature\n[ ] 1.1 Work\n".to_owned()).expect("task list"),
                Crew::solo(member).expect("solo"),
            ))
            .expect("insert team");
        parts.store.save(&state).await.expect("save state");

        let mut no_landlock_spec = crate::process::ProcessSpec {
            program: Program::from_str("/usr/bin/true").expect("program"),
            args: Vec::new(),
            env: claude_run_env(&fake_home),
            working_dir: abs(&worktree),
            stdout_file: home_root.join("stdout.log"),
            stderr_file: home_root.join("stderr.log"),
            remove: Vec::new(),
        };
        let err = super::super::sandbox::apply_sandbox(
            &parts,
            &job,
            None,
            Some(KernelSupport::NoLandlock),
            &mut no_landlock_spec,
        )
        .await
        .expect_err("per-agent full override must not silently run unrestricted when kernel lacks Landlock");
        assert!(
            matches!(
                err,
                RunError::SandboxUnavailable {
                    source: SandboxUnavailableError::NoLandlock,
                    ..
                }
            ),
            "expected SandboxUnavailable::NoLandlock, got {err:?}"
        );

        let mut full_spec = crate::process::ProcessSpec {
            program: Program::from_str("/usr/bin/true").expect("program"),
            args: Vec::new(),
            env: claude_run_env(&fake_home),
            working_dir: abs(&worktree),
            stdout_file: home_root.join("stdout.log"),
            stderr_file: home_root.join("stderr.log"),
            remove: Vec::new(),
        };
        super::super::sandbox::apply_sandbox(&parts, &job, None, Some(full_kernel()), &mut full_spec)
            .await
            .expect("full kernel applies per-agent full sandbox");
        assert!(full_spec.args.iter().any(|arg| arg == "sandbox-exec"));
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        assert!(rules["readable"].is_array(), "expected full mode readable list");
    }

    #[tokio::test]
    async fn apply_sandbox_resolves_state_when_global_off_has_investigator_override_and_display_name() {
        use agent_core::config::Program;
        use agent_core::ids::{InvestigatorName, TeamId};
        use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team};

        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");

        let (mut parts, mut job, _ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let config_toml = format!(
            "\
[sandbox]
mode = \"off\"
[agents.claude-1]
cli = \"claude\"
[investigators.inv-claude]
cli = \"claude\"
account = \"fixture\"
sandbox = \"full\"
[accounts.fixture]
owner = \"inv\"
[accounts.fixture.env]
CLAUDE_CONFIG_DIR = \"{}\"
[tiers]
normal = [\"claude-1\"]
[binaries]
claude = \"/usr/bin/true\"
",
            fake_home.join(".claude-agent").display()
        );
        parts.config = Arc::new(Config::from_toml_str(&config_toml).expect("parse config"));
        job.identity = CommitIdentity::new(
            "inv-claude (team-agents)".to_owned(),
            "inv-claude@example.com".to_owned(),
            None,
        );

        let member = Member::new(
            job.task.clone(),
            Participant::Investigator(InvestigatorName::from_str("inv-claude").expect("investigator")),
        );
        let mut state = State::new();
        state
            .insert_team(Team::new(
                TeamId::from_str("team-20261209-100000-a1b2").expect("team"),
                "example".parse().expect("repo"),
                "2026-12-09T10:00:00Z".parse().expect("ts"),
                MergeMode::Autopilot,
                TaskListText::new("Build.\n\n1. Feature\n[ ] 1.1 Work\n".to_owned()).expect("task list"),
                Crew::solo(member).expect("solo"),
            ))
            .expect("insert team");
        parts.store.save(&state).await.expect("save state");

        let mut no_landlock_spec = crate::process::ProcessSpec {
            program: Program::from_str("/usr/bin/true").expect("program"),
            args: Vec::new(),
            env: claude_run_env(&fake_home),
            working_dir: abs(&worktree),
            stdout_file: home_root.join("stdout.log"),
            stderr_file: home_root.join("stderr.log"),
            remove: Vec::new(),
        };
        let err = super::super::sandbox::apply_sandbox(
            &parts,
            &job,
            None,
            Some(KernelSupport::NoLandlock),
            &mut no_landlock_spec,
        )
        .await
        .expect_err("investigator full override must not silently run unrestricted when kernel lacks Landlock");
        assert!(
            matches!(
                err,
                RunError::SandboxUnavailable {
                    source: SandboxUnavailableError::NoLandlock,
                    ..
                }
            ),
            "expected SandboxUnavailable::NoLandlock, got {err:?}"
        );

        let mut full_spec = crate::process::ProcessSpec {
            program: Program::from_str("/usr/bin/true").expect("program"),
            args: Vec::new(),
            env: claude_run_env(&fake_home),
            working_dir: abs(&worktree),
            stdout_file: home_root.join("stdout.log"),
            stderr_file: home_root.join("stderr.log"),
            remove: Vec::new(),
        };
        super::super::sandbox::apply_sandbox(&parts, &job, None, Some(full_kernel()), &mut full_spec)
            .await
            .expect("full kernel applies investigator full sandbox");
        assert!(full_spec.args.iter().any(|arg| arg == "sandbox-exec"));
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        assert!(rules["readable"].is_array(), "expected full mode readable list");
    }

    #[tokio::test]
    async fn prepare_leaves_agents_prompts_dir_unset_until_set_prompts_dir_applies_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&home_root).expect("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("fake home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let launch = prepare(&parts, &job, None, Some(&ctx), Some(KernelSupport::NoLandlock))
            .await
            .expect("prepare");
        let key = agent_core::config::EnvName::from_str(crate::store::PROMPTS_DIR_VARIABLE).expect("env name");

        assert_eq!(launch.process.env.get(&key).map(String::as_str), None);
    }

    #[tokio::test]
    async fn set_prompts_dir_overrides_agents_prompts_dir_in_launch_environment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&home_root).expect("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("fake home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let mut launch = prepare(&parts, &job, None, Some(&ctx), Some(KernelSupport::NoLandlock))
            .await
            .expect("prepare");
        let custom = Path::new("/opt/team-agents/prompts");
        super::super::set_prompts_dir(&mut launch, custom).expect("set prompts dir");
        let key = agent_core::config::EnvName::from_str(crate::store::PROMPTS_DIR_VARIABLE).expect("env name");

        assert_eq!(
            launch.process.env.get(&key).map(String::as_str),
            Some("/opt/team-agents/prompts")
        );
    }

    #[tokio::test]
    async fn set_prompts_dir_refuses_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&home_root).expect("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("fake home");

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let mut launch = prepare(&parts, &job, None, Some(&ctx), Some(KernelSupport::NoLandlock))
            .await
            .expect("prepare");
        let bad = Path::new(std::ffi::OsStr::from_bytes(b"/opt/\xff\xfe"));

        let err = super::super::set_prompts_dir(&mut launch, bad).expect_err("non-utf8 path must fail");
        assert!(matches!(err, RunError::PathNotUtf8 { path } if path == bad));
    }

    #[tokio::test]
    async fn a_sandboxed_launch_turns_off_git_maintenance() {
        use agent_core::config::EnvName;

        let name = |s: &str| EnvName::from_str(s).expect("env name");
        for mode in ["writes", "full"] {
            let dir = outside_tmp_dir();
            let home_root = dir.path().join("agents-home");
            let worktree = dir.path().join("wt");
            let fake_home = dir.path().join("home");
            std::fs::create_dir_all(&worktree).expect("wt");
            std::fs::create_dir_all(&fake_home).expect("home");

            let config_extra = format!("[sandbox]\nmode = \"{mode}\"\n");
            let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, &config_extra).await;
            let unsandboxed = super::super::prepare_unsandboxed(&parts, &job, None)
                .await
                .expect("unsandboxed launch")
                .process
                .env;
            let sandboxed = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
                .await
                .expect("sandboxed launch")
                .process
                .env;

            let unsandboxed_count: usize = unsandboxed
                .get(&name("GIT_CONFIG_COUNT"))
                .expect("unsandboxed GIT_CONFIG_COUNT")
                .parse()
                .expect("numeric unsandboxed count");
            let sandboxed_count: usize = sandboxed
                .get(&name("GIT_CONFIG_COUNT"))
                .expect("sandboxed GIT_CONFIG_COUNT")
                .parse()
                .expect("numeric sandboxed count");

            assert_eq!(
                sandboxed_count,
                unsandboxed_count + 1,
                "mode {mode} must add one git config slot"
            );

            for i in 0..unsandboxed_count {
                let key_var = name(&format!("GIT_CONFIG_KEY_{i}"));
                let val_var = name(&format!("GIT_CONFIG_VALUE_{i}"));
                assert_eq!(
                    sandboxed.get(&key_var),
                    unsandboxed.get(&key_var),
                    "mode {mode} must preserve slot {i} key"
                );
                assert_eq!(
                    sandboxed.get(&val_var),
                    unsandboxed.get(&val_var),
                    "mode {mode} must preserve slot {i} value"
                );
            }

            let added_key = name(&format!("GIT_CONFIG_KEY_{unsandboxed_count}"));
            let added_val = name(&format!("GIT_CONFIG_VALUE_{unsandboxed_count}"));
            assert_eq!(
                sandboxed.get(&added_key).map(String::as_str),
                Some("maintenance.auto"),
                "mode {mode} must set maintenance.auto"
            );
            assert_eq!(
                sandboxed.get(&added_val).map(String::as_str),
                Some("false"),
                "mode {mode} must set maintenance.auto=false"
            );
        }
    }

    /// The environment a launch in `mode` gives the agent, with `agent_env` as the `[agent_env]` of `secrets.toml`.
    async fn launch_env_in_mode(mode: &str, agent_env: &str) -> BTreeMap<agent_core::config::EnvName, String> {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        let config_extra = format!("[sandbox]\nmode = \"{mode}\"\n");
        let (mut parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, &config_extra).await;
        let secrets_toml = format!(
            "[agent_env]\nHOME = \"{}\"\nCLAUDE_CONFIG_DIR = \"{}\"\n{agent_env}",
            fake_home.display(),
            fake_home.join(".claude-agent").display()
        );
        parts.secrets = Arc::new(Secrets::parse(&secrets_toml, 0o600).expect("parse secrets"));
        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("launch")
            .process
            .env
    }

    fn global_git_config(env: &BTreeMap<agent_core::config::EnvName, String>) -> Option<&str> {
        let key = agent_core::config::EnvName::from_str("GIT_CONFIG_GLOBAL").expect("env name");
        env.get(&key).map(String::as_str)
    }

    // #766: in `full` the user's ~/.gitconfig is not readable, and git exits 128 on an unreadable global
    // configuration; the run's identity, signing and hooks come through the environment anyway.
    #[tokio::test]
    async fn a_full_launch_points_git_global_config_at_dev_null() {
        let env = launch_env_in_mode("full", "").await;
        assert_eq!(global_git_config(&env), Some("/dev/null"));
    }

    // In `writes` the user's ~/.gitconfig stays readable, and with it the credential helpers it names.
    #[tokio::test]
    async fn a_writes_launch_keeps_the_users_git_global_config() {
        let env = launch_env_in_mode("writes", "").await;
        assert_eq!(global_git_config(&env), None);
    }

    #[tokio::test]
    async fn an_off_launch_keeps_the_users_git_global_config() {
        let env = launch_env_in_mode("off", "").await;
        assert_eq!(global_git_config(&env), None);
    }

    // A global configuration the human named in `[agent_env]` is theirs to make readable (`extra_readable`).
    #[tokio::test]
    async fn a_full_launch_keeps_a_git_global_config_named_in_agent_env() {
        let env = launch_env_in_mode("full", "GIT_CONFIG_GLOBAL = \"/opt/agents/gitconfig\"\n").await;
        assert_eq!(global_git_config(&env), Some("/opt/agents/gitconfig"));
    }

    fn temp_dir_env(env: &BTreeMap<agent_core::config::EnvName, String>) -> Option<&str> {
        let key = agent_core::config::EnvName::from_str("TMPDIR").expect("env name");
        env.get(&key).map(String::as_str)
    }

    // #771: without TMPDIR, SQLite (and other programs) fall back to /var/tmp, which `access()` reports writable but
    // the sandbox does not let the run write: the run is told its private directory, which its rules made writable.
    #[tokio::test]
    async fn a_full_launch_names_the_writable_temp_dir_in_tmpdir() {
        let launch = launch_task_in_mode("full", "", "").await;
        let temp = agent_core::sandbox::cli_socket_root().join(launch.task_dir.file_name().expect("task name"));
        assert_eq!(temp_dir_env(&launch.env), Some(temp.to_str().expect("utf8")));
    }

    #[tokio::test]
    async fn a_writes_launch_names_the_writable_temp_dir_in_tmpdir() {
        let launch = launch_task_in_mode("writes", "", "").await;
        let temp = agent_core::sandbox::cli_socket_root().join(launch.task_dir.file_name().expect("task name"));
        assert_eq!(temp_dir_env(&launch.env), Some(temp.to_str().expect("utf8")));
    }

    // Without a sandbox every directory the user may write stays writable: the environment is left as it is.
    #[tokio::test]
    async fn an_off_launch_adds_no_tmpdir() {
        let env = launch_env_in_mode("off", "").await;
        assert_eq!(temp_dir_env(&env), None);
    }

    // Item 7.1: a TMPDIR the human named in `[agent_env]` does not win over the run's own private directory, the only
    // temporary place the rules grant.
    #[tokio::test]
    async fn a_full_launch_keeps_a_tmpdir_named_in_agent_env() {
        let launch = launch_task_in_mode("full", "", "TMPDIR = \"/opt/agents/tmp\"\n").await;
        let temp = agent_core::sandbox::cli_socket_root().join(launch.task_dir.file_name().expect("task name"));
        assert_eq!(temp_dir_env(&launch.env), Some(temp.to_str().expect("utf8")));
    }
    #[tokio::test]
    async fn private_cache_variables_override_accounts_and_secrets_only_when_sandboxed() {
        for mode in ["writes", "full", "off"] {
            let dir = outside_tmp_dir();
            let home_root = dir.path().join("agents-home");
            let worktree = dir.path().join("wt");
            let fake_home = dir.path().join("home");
            std::fs::create_dir_all(&worktree).expect("worktree");
            std::fs::create_dir_all(&fake_home).expect("home");
            let (mut parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
            let config = format!(
                "[sandbox]\nmode = \"{mode}\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"alt\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n[accounts.alt]\nowner = \"claude\"\n[accounts.alt.env]\nCARGO_HOME = \"/account/cargo\"\nCLAUDE_CONFIG_DIR = \"{}\"\n",
                fake_home.join("account-claude").display(),
            );
            parts.config = Arc::new(Config::from_toml_str(&config).expect("config"));
            parts.secrets = Arc::new(
                Secrets::parse(
                    &format!(
                        "[agent_env]\nHOME = \"{}\"\nGOCACHE = \"/secret/go-build\"\n",
                        fake_home.display()
                    ),
                    0o600,
                )
                .expect("secrets"),
            );
            let account = "alt".parse().expect("account");
            let expected = super::super::prepare_unsandboxed(&parts, &job, Some(&account))
                .await
                .expect("off spec")
                .process;
            let process = prepare(&parts, &job, Some(&account), Some(&ctx), Some(full_kernel()))
                .await
                .expect("launch")
                .process;
            if mode == "off" {
                assert_eq!(process.program, expected.program);
                assert_eq!(process.args, expected.args);
                assert_eq!(process.env, expected.env);
                assert_eq!(process.working_dir, expected.working_dir);
                assert_eq!(process.stdout_file, expected.stdout_file);
                assert_eq!(process.stderr_file, expected.stderr_file);
                assert!(!parts.store.home().task_dir(&job.task).join("cache").exists());
                continue;
            }
            for (key, relative) in [
                ("CARGO_HOME", "cargo"),
                ("GOPATH", "go"),
                ("GOMODCACHE", "go/pkg/mod"),
                ("GOCACHE", "go-build"),
                ("XDG_CACHE_HOME", "xdg"),
            ] {
                let path = parts.store.home().task_dir(&job.task).join("cache").join(relative);
                let key = agent_core::config::EnvName::from_str(key).expect("key");
                assert_eq!(process.env.get(&key), Some(&path.to_str().expect("utf8").to_owned()));
                assert!(path.is_dir(), "cache directory {path:?} must exist before starting");
            }
        }
    }
    #[tokio::test]
    async fn private_cache_creation_failure_prevents_launch() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(&fake_home).expect("home");
        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        parts.config = Arc::new(Config::from_toml_str(&format!(
            "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"alt\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n[accounts.alt]\nowner = \"claude\"\n[accounts.alt.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n", fake_home.join("account-claude").display()
        )).expect("account config"));
        let task_dir = parts.store.home().task_dir(&job.task);
        std::fs::create_dir_all(&task_dir).expect("task directory");
        std::fs::write(task_dir.join("cache"), "not a directory").expect("block cache creation");
        let account = "alt".parse().expect("account");
        let result = prepare(&parts, &job, Some(&account), Some(&ctx), Some(full_kernel())).await;
        assert!(matches!(result, Err(RunError::LayDown { path, .. }) if path == task_dir.join("cache/cargo")));
    }
    /// The configuration of a writes-mode claude agent whose account sets `CLAUDE_CONFIG_DIR` to `value`.
    fn claude_account_config(value: &str) -> Config {
        Config::from_toml_str(&format!(
            "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"fixture\"\n[accounts.fixture]\nowner = \"claude\"\n[accounts.fixture.env]\nCLAUDE_CONFIG_DIR = \"{value}\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n"
        ))
        .expect("account config")
    }

    // Item 4.1, findings 6 and 9: the global [agent_env] cannot satisfy the account's missing variable.
    #[tokio::test]
    async fn a_global_cli_variable_does_not_satisfy_a_missing_account_setting() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        parts.config = Arc::new(
            Config::from_toml_str(
                "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n",
            )
            .expect("config without account"),
        );
        let secrets = format!(
            "[agent_env]\nHOME = \"{}\"\nCLAUDE_CONFIG_DIR = \"{}\"\n",
            fake_home.display(),
            fake_home.join(".claude-agent").display()
        );
        parts.secrets = Arc::new(Secrets::parse(&secrets, 0o600).expect("secrets"));

        let result = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await;
        assert!(matches!(
            result,
            Err(RunError::SandboxCliVariableMissing {
                variable: "CLAUDE_CONFIG_DIR",
                ..
            })
        ));
    }

    // Item 4.1, findings 1 and 6: a variable that names the CLI's default directory refuses the start.
    #[tokio::test]
    async fn an_account_variable_that_names_the_default_directory_refuses_the_start() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        parts.config = Arc::new(claude_account_config(&fake_home.join(".claude").display().to_string()));

        let result = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await;
        assert!(matches!(
            result,
            Err(RunError::SandboxCliVariableOverlaps {
                variable: "CLAUDE_CONFIG_DIR",
                ..
            })
        ));
    }

    // Item 4.1, findings 2 and 6: a variable that is a symbolic link to the default directory refuses the start.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_account_variable_linked_to_the_default_directory_refuses_the_start() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(fake_home.join(".claude")).expect("default directory");
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(fake_home.join(".claude"), &alias).expect("symlink");
        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        parts.config = Arc::new(claude_account_config(&alias.display().to_string()));

        let result = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await;
        assert!(matches!(
            result,
            Err(RunError::SandboxCliVariableOverlaps {
                variable: "CLAUDE_CONFIG_DIR",
                ..
            })
        ));
    }

    // Item 4.1, review fix pass 2, finding 13: a variable whose path cannot be resolved refuses the start with the path
    // and the operating system's cause; the run never reaches its CLI.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_variable_through_a_regular_file_refuses_the_start_as_unresolved() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("regular file");
        let unresolvable = blocker.join("config");
        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        parts.config = Arc::new(claude_account_config(&unresolvable.display().to_string()));

        let result = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await;
        let (path, source) = match result {
            Err(RunError::SandboxPathUnresolved { path, source }) => (path, source),
            Err(other) => panic!("expected SandboxPathUnresolved, got {other:?}"),
            Ok(_) => panic!("a variable through a regular file must refuse the start"),
        };
        assert_eq!(path, unresolvable);
        assert_eq!(source.kind(), std::io::ErrorKind::NotADirectory);
    }

    /// The `writable` list of the task's `sandbox-rules.json`.
    fn writable_of(parts: &EngineParts, job: &RunJob) -> Vec<String> {
        let rules_text = std::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task)).expect("rules file");
        let rules: serde_json::Value = serde_json::from_str(&rules_text).expect("rules json");
        rules["writable"]
            .as_array()
            .expect("writable array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    // Rule (#860): after `agent swap` the task keeps its branch under the first agent's name; the new agent's run may
    // write that branch's ref and reflog, so its commits do not fail on the ref lock.
    #[tokio::test]
    async fn a_swapped_task_may_write_its_branch_in_the_first_agents_namespace() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        git_out(
            &worktree,
            &[
                "symbolic-ref",
                "HEAD",
                "refs/heads/agents/second-codex/task-20261209-100000-a1b2-1.1",
            ],
        );

        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("writes mode prepares");

        let writable = writable_of(&parts, &job);
        for root in ["refs/heads/agents", "logs/refs/heads/agents"] {
            let path = worktree.join(".git").join(root).join("second-codex");
            assert!(path.is_dir(), "{} must exist before the start", path.display());
            assert!(
                writable.iter().any(|granted| Path::new(granted) == path),
                "the first agent's {root} directory must be writable: {writable:?}"
            );
        }
    }

    // Rule (#860): live, the task's worktree is a linked worktree and the git common directory lies inside the
    // repository's checkout, which the filter of user-supplied paths refuses; the first agent's ref and reflog
    // directories must still be granted.
    #[tokio::test]
    async fn a_swapped_task_in_a_linked_worktree_may_write_the_first_agents_namespace() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let checkout = dir.path().join("repo");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&checkout, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }
        let (parts, mut job, ctx) =
            setup_parts(&home_root, &checkout, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        git_out(
            &checkout,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "--quiet",
                "-m",
                "first",
            ],
        );
        git_out(
            &checkout,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "agents/second-codex/task-20261209-100000-a1b2-1.1",
                worktree.to_str().expect("utf8 path"),
            ],
        );
        job.working_dir = abs(&worktree);

        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("full mode prepares");

        let writable = writable_of(&parts, &job);
        for root in ["refs/heads/agents", "logs/refs/heads/agents"] {
            let path = checkout.join(".git").join(root).join("second-codex");
            assert!(
                writable.iter().any(|granted| Path::new(granted) == path),
                "the first agent's {root} directory must be writable from a linked worktree: {writable:?}"
            );
        }
    }

    // Rule (#860): only the namespace of the task's own branch is added; a run on its own or a plain branch gets no
    // other agent's refs.
    #[tokio::test]
    async fn a_run_on_its_own_or_a_plain_branch_gets_no_other_agents_refs() {
        for branch in [
            "refs/heads/agents/claude-1/task-20261209-100000-a1b2",
            "refs/heads/feature",
        ] {
            let dir = outside_tmp_dir();
            let home_root = dir.path().join("agents-home");
            let worktree = dir.path().join("wt");
            let fake_home = dir.path().join("home");
            for path in [&worktree, &fake_home] {
                std::fs::create_dir_all(path).expect("dir");
            }
            let (parts, job, ctx) =
                setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
            git_out(&worktree, &["symbolic-ref", "HEAD", branch]);

            prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
                .await
                .expect("writes mode prepares");

            let refs_root = worktree.join(".git").join("refs/heads/agents");
            let granted: Vec<String> = writable_of(&parts, &job)
                .into_iter()
                .filter(|path| Path::new(path).starts_with(&refs_root))
                .collect();
            assert_eq!(
                granted,
                vec![refs_root.join("claude-1").display().to_string()],
                "branch {branch}: only the run's own ref directory is granted"
            );
        }
    }

    // Rule (#860): the owner of a branch is the second segment of `agents/<owner>/<rest>`, and only when it is another
    // agent than the run's.
    #[test]
    fn foreign_branch_owner_names_another_agents_namespace_only() {
        use agent_core::ids::BranchName;
        let owner = super::super::sandbox::foreign_branch_owner;
        let agent = AgentName::from_str("claude-1").expect("agent");
        let branch = |name: &str| BranchName::from_str(name).expect("branch");

        assert_eq!(
            owner(Some(&agent), Some(&branch("agents/second-codex/task-1-1.1"))),
            Some(AgentName::from_str("second-codex").expect("agent"))
        );
        assert_eq!(owner(Some(&agent), Some(&branch("agents/claude-1/task-1"))), None);
        assert_eq!(owner(Some(&agent), Some(&branch("feature"))), None);
        assert_eq!(owner(Some(&agent), Some(&branch("agents/second-codex"))), None);
        assert_eq!(owner(Some(&agent), None), None);
        assert_eq!(
            owner(None, Some(&branch("agents/second-codex/task-1"))),
            Some(AgentName::from_str("second-codex").expect("agent"))
        );
    }

    /// A launch of `mode` with the account's and the secrets' variables given as TOML lines, and what it left behind.
    struct TaskLaunch {
        /// The environment the CLI is started with.
        env: BTreeMap<agent_core::config::EnvName, String>,
        /// The run's task directory, which holds its private temporary directory and caches.
        task_dir: std::path::PathBuf,
        /// Fake `HOME` of the run; `~/.serena` of it must not be created by the launch.
        fake_home: std::path::PathBuf,
        /// Keeps the fixture on disk until the assertions are done.
        _dir: tempfile::TempDir,
    }

    async fn launch_task_in_mode(mode: &str, account_env: &str, agent_env: &str) -> TaskLaunch {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(&fake_home).expect("home");
        let (mut parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        parts.config = Arc::new(
            Config::from_toml_str(&format!(
                "[sandbox]\nmode = \"{mode}\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"fixture\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n[accounts.fixture]\nowner = \"claude\"\n[accounts.fixture.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n{account_env}",
                fake_home.join(".claude-agent").display(),
            ))
            .expect("config"),
        );
        parts.secrets = Arc::new(
            Secrets::parse(
                &format!("[agent_env]\nHOME = \"{}\"\n{agent_env}", fake_home.display()),
                0o600,
            )
            .expect("secrets"),
        );
        let account = "fixture".parse().expect("account");
        let env = prepare(&parts, &job, Some(&account), Some(&ctx), Some(full_kernel()))
            .await
            .expect("launch")
            .process
            .env;
        let task_dir = parts.store.home().task_dir(&job.task);
        TaskLaunch {
            env,
            task_dir,
            fake_home,
            _dir: dir,
        }
    }

    fn env_value<'a>(env: &'a BTreeMap<agent_core::config::EnvName, String>, key: &str) -> Option<&'a str> {
        let key = agent_core::config::EnvName::from_str(key).expect("env name");
        env.get(&key).map(String::as_str)
    }

    // K1: a sandboxed run's temporary files are its own, so TMPDIR, TMP and TEMP name its private directory under the
    // socket root, which exists before the start and is the only temporary place the rules grant.
    #[tokio::test]
    async fn a_sandboxed_launch_names_its_private_dir_in_all_temp_variables() {
        for mode in ["writes", "full"] {
            let launch = launch_task_in_mode(mode, "", "").await;
            let temp = agent_core::sandbox::cli_socket_root().join(launch.task_dir.file_name().expect("task name"));
            let temp_text = temp.to_str().expect("utf8");
            for key in ["TMPDIR", "TMP", "TEMP"] {
                assert_eq!(env_value(&launch.env, key), Some(temp_text), "{key} in mode {mode}");
            }
            assert!(
                temp.is_dir(),
                "the run's private directory must exist before the start in mode {mode}"
            );
        }
    }

    // K1: a TMPDIR the account or the secrets name does not win over the run's private directory.
    #[tokio::test]
    async fn an_account_or_secret_tmpdir_does_not_win_in_a_sandboxed_launch() {
        let account = launch_task_in_mode("writes", "TMPDIR = \"/account/tmp\"\n", "").await;
        let secret = launch_task_in_mode("writes", "", "TMPDIR = \"/secret/tmp\"\n").await;
        // Each launch has its own fixture, so each expects the private directory of its own task.
        let account_tmp = agent_core::sandbox::cli_socket_root().join(account.task_dir.file_name().expect("task name"));
        let secret_tmp = agent_core::sandbox::cli_socket_root().join(secret.task_dir.file_name().expect("task name"));
        assert_eq!(env_value(&account.env, "TMPDIR"), account_tmp.to_str());
        assert_eq!(env_value(&secret.env, "TMPDIR"), secret_tmp.to_str());
    }

    // K2: Serena's data is the task's own; the launch creates no `~/.serena` for the run.
    #[tokio::test]
    async fn a_sandboxed_launch_names_the_task_serena_home_and_creates_no_home_serena() {
        for mode in ["writes", "full"] {
            let launch = launch_task_in_mode(mode, "", "").await;
            let serena = launch.task_dir.join("cache/serena");
            assert_eq!(
                env_value(&launch.env, "SERENA_HOME"),
                serena.to_str(),
                "SERENA_HOME in mode {mode}"
            );
            assert!(
                serena.is_dir(),
                "the task's Serena home must exist before the start in mode {mode}"
            );
            assert!(
                !launch.fake_home.join(".serena").exists(),
                "a sandboxed launch must not create ~/.serena in mode {mode}"
            );
        }
    }

    // K2: the human's Serena settings still hold: the task's Serena home starts with a copy of `~/.serena`'s config.
    #[tokio::test]
    async fn the_task_serena_home_starts_with_a_copy_of_the_serena_config() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(fake_home.join(".serena")).expect("serena home");
        std::fs::write(fake_home.join(".serena/serena_config.yml"), "web_dashboard: false\n").expect("config");
        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        let account = "fixture".parse().expect("account");
        prepare(&parts, &job, Some(&account), Some(&ctx), Some(full_kernel()))
            .await
            .expect("launch");
        let copied = parts
            .store
            .home()
            .task_dir(&job.task)
            .join("cache/serena/serena_config.yml");
        assert_eq!(
            std::fs::read_to_string(copied).expect("copied config"),
            "web_dashboard: false\n"
        );
    }

    // The off mode keeps its environment: no private temporary directory and no Serena home are named.
    #[tokio::test]
    async fn an_off_launch_names_no_task_serena_home() {
        let launch = launch_task_in_mode("off", "", "").await;
        assert_eq!(env_value(&launch.env, "SERENA_HOME"), None);
        assert_eq!(env_value(&launch.env, "TMP"), None);
        assert_eq!(env_value(&launch.env, "TEMP"), None);
    }

    /// Removes the socket directory a test launch creates under `/tmp`, when the test ends.
    struct SocketDirGuard(std::path::PathBuf);

    impl Drop for SocketDirGuard {
        fn drop(&mut self) {
            // Only a leftover of a failed test is removed here; a missing directory is the expected state.
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => eprintln!("cannot remove the test socket directory {}: {error}", self.0.display()),
            }
        }
    }

    /// Launches `cli` (named `cli_name` in the configuration) for the task `task` in `mode`, with the account's
    /// variables given as TOML lines after the account's own table.
    async fn launch_cli_for_task(
        cli: CliKind,
        cli_name: &str,
        task: &str,
        mode: &str,
        account_env: &str,
    ) -> (TaskLaunch, SocketDirGuard) {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(&fake_home).expect("home");
        let (mut parts, mut job, mut ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        job.task = TaskId::from_str(task).expect("task id");
        job.cli = cli;
        ctx.agent = AgentName::from_str(&format!("{cli_name}-1")).expect("agent name");
        let binary = match cli {
            CliKind::Gemini => "agy",
            CliKind::Claude | CliKind::Codex | CliKind::Opencode => cli_name,
        };
        parts.config = Arc::new(
            Config::from_toml_str(&format!(
                "[sandbox]\nmode = \"{mode}\"\n[agents.{cli_name}-1]\ncli = \"{cli_name}\"\naccount = \"fixture\"\n[tiers]\nnormal = [\"{cli_name}-1\"]\n[binaries]\n{binary} = \"/usr/bin/true\"\n[accounts.fixture]\nowner = \"{cli_name}\"\n[accounts.fixture.env]\nCLAUDE_CONFIG_DIR = \"{}\"\nCODEX_HOME = \"{}\"\nXDG_CONFIG_HOME = \"{}\"\nXDG_DATA_HOME = \"{}\"\nXDG_STATE_HOME = \"{}\"\n{account_env}",
                fake_home.join(".claude-agent").display(),
                fake_home.join(".codex-agent").display(),
                fake_home.join("xdg-config").display(),
                fake_home.join("xdg-data").display(),
                fake_home.join("xdg-state").display(),
            ))
            .expect("config"),
        );
        let account = "fixture".parse().expect("account");
        let env = prepare(&parts, &job, Some(&account), Some(&ctx), Some(full_kernel()))
            .await
            .expect("launch")
            .process
            .env;
        let task_dir = parts.store.home().task_dir(&job.task);
        let socket_dir = agent_core::sandbox::cli_socket_root().join(task);
        (
            TaskLaunch {
                env,
                task_dir,
                fake_home,
                _dir: dir,
            },
            SocketDirGuard(socket_dir),
        )
    }

    // K1: claude binds its sockets under `/tmp` unless its runtime directory is short and its own: the run names
    // its task's socket directory in XDG_RUNTIME_DIR, which the rules grant and which is created before the start.
    #[tokio::test]
    async fn a_sandboxed_claude_launch_names_its_socket_dir_in_xdg_runtime_dir() {
        for (mode, task) in [
            ("writes", "task-20261209-100010-c1a1"),
            ("full", "task-20261209-100011-c1a2"),
        ] {
            let (launch, guard) = launch_cli_for_task(CliKind::Claude, "claude", task, mode, "").await;
            let socket_dir = guard.0.clone();
            assert_eq!(
                env_value(&launch.env, "XDG_RUNTIME_DIR"),
                socket_dir.to_str(),
                "XDG_RUNTIME_DIR in mode {mode}"
            );
            assert!(
                socket_dir.is_dir(),
                "the socket directory must exist before the start in mode {mode}"
            );
            let mode_bits = std::fs::metadata(&socket_dir)
                .expect("socket dir metadata")
                .permissions();
            let mode_bits = std::os::unix::fs::PermissionsExt::mode(&mode_bits) & 0o777;
            assert_eq!(mode_bits, 0o700, "the socket directory is private in mode {mode}");
        }
    }

    // K1: opencode's pty helper binds under `/tmp` whatever TMPDIR says; its socket directory is the task's own.
    #[tokio::test]
    async fn a_sandboxed_opencode_launch_names_its_socket_dir_for_the_pty_helper() {
        let (launch, guard) =
            launch_cli_for_task(CliKind::Opencode, "opencode", "task-20261209-100012-o1a1", "writes", "").await;
        assert_eq!(
            env_value(&launch.env, "OPENCODE_PTY_SOCKET_DIR"),
            guard.0.to_str(),
            "OPENCODE_PTY_SOCKET_DIR"
        );
        assert!(guard.0.is_dir(), "the socket directory must exist before the start");
    }

    // K1: codex keeps its files in its own directories and gets no CLI-specific socket variable.
    #[tokio::test]
    async fn a_sandboxed_codex_launch_names_no_cli_socket_variable() {
        let (launch, guard) =
            launch_cli_for_task(CliKind::Codex, "codex", "task-20261209-100013-x1a1", "writes", "").await;
        assert_eq!(env_value(&launch.env, "XDG_RUNTIME_DIR"), None);
        assert_eq!(env_value(&launch.env, "OPENCODE_PTY_SOCKET_DIR"), None);
        assert_eq!(env_value(&launch.env, "TMPDIR"), guard.0.to_str());
        assert!(guard.0.is_dir(), "codex gets its private temporary directory");
    }

    // R1: every CLI's run gets its own private socket directory as TMPDIR, TMP and TEMP, and the rules grant it
    // writable to that run only.
    #[tokio::test]
    async fn every_cli_gets_its_private_dir_as_tmpdir() {
        let cases = [
            (CliKind::Claude, "claude", "task-20261209-100101-c1a1"),
            (CliKind::Codex, "codex", "task-20261209-100102-x1a1"),
            (CliKind::Opencode, "opencode", "task-20261209-100103-o1a1"),
            (CliKind::Gemini, "gemini", "task-20261209-100104-g1a1"),
        ];
        for mode in ["writes", "full"] {
            for (cli, cli_name, task) in cases {
                let (launch, guard) = launch_cli_for_task(cli, cli_name, task, mode, "").await;
                let dir = guard.0.to_str().expect("utf8 socket dir");
                for key in ["TMPDIR", "TMP", "TEMP"] {
                    assert_eq!(env_value(&launch.env, key), Some(dir), "{key} of {cli:?} in {mode}");
                }
                assert!(
                    guard.0.is_dir(),
                    "the private directory must exist for {cli:?} in {mode}"
                );
                let permissions = std::fs::metadata(&guard.0).expect("socket dir metadata").permissions();
                let mode_bits = std::os::unix::fs::PermissionsExt::mode(&permissions) & 0o777;
                assert_eq!(
                    mode_bits, 0o700,
                    "the private directory is private for {cli:?} in {mode}"
                );
                let rules: serde_json::Value = serde_json::from_str(
                    &std::fs::read_to_string(launch.task_dir.join("sandbox-rules.json")).expect("read rules"),
                )
                .expect("rules json");
                let writable = rules["writable"].as_array().expect("writable grants");
                assert!(
                    writable.iter().any(|grant| grant.as_str() == Some(dir)),
                    "the private directory of {cli:?} in {mode} is granted writable: {writable:?}"
                );
            }
        }
    }

    // R3: a run's temporary directory plus 64 bytes must stay within the 107-byte socket path limit; a path at the
    // limit is accepted, and a longer one is refused with the path when the run is laid down.
    #[tokio::test]
    async fn a_temporary_dir_without_room_for_a_socket_is_refused() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("home");
        let (parts, job, _ctx) = setup_parts(&home_root, &worktree, &fake_home, "").await;
        let task = job.task.as_str();
        let root_at_limit_len = 107 - 64 - 1 - task.len();
        let root_at_limit = PathBuf::from(format!("/{}", "r".repeat(root_at_limit_len - 1)));
        let at_limit = root_at_limit.join(task);
        assert_eq!(at_limit.as_os_str().len() + 64, 107);
        super::super::sandbox::private_dirs_in(&parts, &job, &root_at_limit)
            .expect("a temporary directory at the socket path limit is accepted");

        let root_over_limit = PathBuf::from(format!("/{}", "r".repeat(root_at_limit_len)));
        let expected = root_over_limit.join(task);
        let Err(err) = super::super::sandbox::private_dirs_in(&parts, &job, &root_over_limit) else {
            panic!("a temporary directory over the socket path limit is refused");
        };
        assert!(
            matches!(
                &err,
                RunError::SandboxTemporaryDirTooLong { path, length, max }
                    if path == &expected && *length == expected.as_os_str().len() && *max == 43
            ),
            "{err:?}"
        );
    }

    // K1: an XDG_RUNTIME_DIR the account names does not win over the task's socket directory.
    #[tokio::test]
    async fn an_account_xdg_runtime_dir_does_not_win_for_claude() {
        let (launch, guard) = launch_cli_for_task(
            CliKind::Claude,
            "claude",
            "task-20261209-100014-a1a1",
            "writes",
            "XDG_RUNTIME_DIR = \"/account/run\"\n",
        )
        .await;
        assert_eq!(env_value(&launch.env, "XDG_RUNTIME_DIR"), guard.0.to_str());
    }

    // Rule (#889): a sandboxed run keeps the previous `sandbox-status` intact while preparing its next run,
    // replacing it atomically only when the new plan is ready.
    #[tokio::test]
    async fn a_sandboxed_run_replaces_the_previous_status_without_removing_it_first() {
        use std::os::unix::fs::PermissionsExt;

        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        let fake_bin = dir.path().join("fake-bin");
        for path in [&worktree, &fake_home, &fake_bin] {
            std::fs::create_dir_all(path).expect("dir");
        }

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"full\"\n").await;
        let status_path = parts.store.home().sandbox_status_file(&job.task);
        std::fs::create_dir_all(status_path.parent().expect("task dir")).expect("create task dir");
        std::fs::write(&status_path, "old\n").expect("write old sandbox-status");

        let entered_fifo = dir.path().join("entered.fifo");
        let release_fifo = dir.path().join("release.fifo");
        let marker = dir.path().join("entered.marker");
        for fifo in [&entered_fifo, &release_fifo] {
            let status = Command::new("mkfifo").arg(fifo).status().expect("mkfifo");
            assert!(status.success(), "mkfifo failed for {}", fifo.display());
        }

        let real_git = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
            .map(|entry| entry.join("git"))
            .find(|candidate| candidate.is_file())
            .expect("real git on PATH");
        let fake_git = fake_bin.join("git");
        std::fs::write(
            &fake_git,
            "#!/bin/sh\nif [ ! -f \"$FAKE_GIT_MARKER\" ]; then\n    : > \"$FAKE_GIT_MARKER\"\n    printf 'entered\\n' > \"$FAKE_GIT_ENTERED\"\n    read _ < \"$FAKE_GIT_RELEASE\"\nfi\nexec \"$FAKE_GIT_REAL\" \"$@\"\n",
        )
        .expect("write fake git");
        std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).expect("chmod fake git");

        let env_name = |name: &str| agent_core::config::EnvName::from_str(name).expect("env name");
        let path_with_fake = format!("{}:{}", fake_bin.display(), std::env::var("PATH").expect("PATH"));
        let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone())
            .with_env(env_name("PATH"), path_with_fake)
            .with_env(env_name("FAKE_GIT_MARKER"), marker.display().to_string())
            .with_env(env_name("FAKE_GIT_ENTERED"), entered_fifo.display().to_string())
            .with_env(env_name("FAKE_GIT_RELEASE"), release_fifo.display().to_string())
            .with_env(env_name("FAKE_GIT_REAL"), real_git.display().to_string());

        let mut spec = crate::process::ProcessSpec {
            program: agent_core::config::Program::from_str("/usr/bin/true").expect("program"),
            args: Vec::new(),
            env: BTreeMap::from([(env_name("HOME"), fake_home.display().to_string())]),
            working_dir: job.working_dir.clone(),
            stdout_file: dir.path().join("stdout.log"),
            stderr_file: dir.path().join("stderr.log"),
            remove: Vec::new(),
        };

        let apply_fut = super::super::sandbox::apply_sandbox_with_git(
            &parts,
            &job,
            &git,
            Some(&ctx),
            Some(full_kernel()),
            &mut spec,
        );
        tokio::pin!(apply_fut);

        let entered = tokio::task::spawn_blocking({
            let entered_fifo = entered_fifo.clone();
            move || std::fs::read_to_string(&entered_fifo)
        });
        tokio::pin!(entered);

        let reached = tokio::select! {
            result = &mut apply_fut => panic!("apply_sandbox_with_git finished before calling git: {result:?}"),
            result = &mut entered => result.expect("join entered").expect("read entered fifo"),
        };
        assert_eq!(reached.trim(), "entered");

        let mid_status = std::fs::read_to_string(&status_path);

        // Release the blocked git child before asserting so a failing assertion never strands it.
        tokio::task::spawn_blocking({
            let release_fifo = release_fifo.clone();
            move || std::fs::write(&release_fifo, "go\n")
        })
        .await
        .expect("join release")
        .expect("write release fifo");

        let apply_result = apply_fut.await;

        assert_eq!(
            mid_status.as_deref().ok(),
            Some("old\n"),
            "sandbox-status must still hold `old` while preparation is in progress: {mid_status:?}"
        );
        assert!(
            matches!(apply_result, Ok(Some(_))),
            "sandboxed preparation must succeed: {apply_result:?}"
        );
        let new_status = std::fs::read_to_string(&status_path).expect("new sandbox-status");
        assert_eq!(
            new_status,
            "sandbox: full (files, signals, abstract_sockets, unix_paths)\n"
        );
    }

    // Rule (#889): an unsandboxed run removes stale `sandbox-status` and `sandbox-rules.json`.
    #[tokio::test]
    async fn an_unsandboxed_run_removes_the_stale_status_and_rules() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }

        let (parts, job, ctx) = setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"off\"\n").await;
        let status_path = parts.store.home().sandbox_status_file(&job.task);
        let rules_path = parts.store.home().sandbox_rules_file(&job.task);
        std::fs::create_dir_all(status_path.parent().expect("task dir")).expect("create task dir");
        std::fs::write(&status_path, "old\n").expect("write stale sandbox-status");
        std::fs::write(&rules_path, "{}\n").expect("write stale sandbox-rules.json");

        prepare(&parts, &job, None, Some(&ctx), Some(full_kernel()))
            .await
            .expect("off mode prepares");

        assert!(!status_path.exists(), "off mode must remove stale sandbox-status");
        assert!(!rules_path.exists(), "off mode must remove stale sandbox-rules.json");
    }

    // Rule (#889): a refused run returns its refusal error unchanged and removes stale sandbox files.
    #[tokio::test]
    async fn a_refused_run_removes_the_stale_status_and_rules() {
        let dir = outside_tmp_dir();
        let home_root = dir.path().join("agents-home");
        let worktree = dir.path().join("wt");
        let fake_home = dir.path().join("home");
        for path in [&worktree, &fake_home] {
            std::fs::create_dir_all(path).expect("dir");
        }

        let (mut parts, job, ctx) =
            setup_parts(&home_root, &worktree, &fake_home, "[sandbox]\nmode = \"writes\"\n").await;
        parts.config = Arc::new(
            Config::from_toml_str(
                "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"/usr/bin/true\"\n",
            )
            .expect("config without account"),
        );
        let status_path = parts.store.home().sandbox_status_file(&job.task);
        let rules_path = parts.store.home().sandbox_rules_file(&job.task);
        std::fs::create_dir_all(status_path.parent().expect("task dir")).expect("create task dir");
        std::fs::write(&status_path, "old\n").expect("write stale sandbox-status");
        std::fs::write(&rules_path, "{}\n").expect("write stale sandbox-rules.json");

        let Err(error) = prepare(&parts, &job, None, Some(&ctx), Some(full_kernel())).await else {
            panic!("missing CLI variable must refuse the run");
        };

        assert!(
            matches!(
                error,
                RunError::SandboxCliVariableMissing {
                    variable: "CLAUDE_CONFIG_DIR",
                    ..
                }
            ),
            "refusal error must be returned unchanged: {error:?}"
        );
        assert!(!status_path.exists(), "refused run must remove stale sandbox-status");
        assert!(!rules_path.exists(), "refused run must remove stale sandbox-rules.json");
    }

    // #901: the gate's tests in a sandboxed run open the test lock named by `TEST_LOCK_FILE`; it lies in the task's tmp,
    // the only `/tmp` path the run may write, instead of the machine's `/tmp/.make.command.lck`.
    #[tokio::test]
    async fn a_sandboxed_launch_names_a_test_lock_file_in_the_task_tmp_dir() {
        for mode in ["writes", "full"] {
            let launch = launch_task_in_mode(mode, "", "").await;
            let lock = launch.task_dir.join("tmp/.make.command.lck");
            assert_eq!(
                env_value(&launch.env, "TEST_LOCK_FILE"),
                lock.to_str(),
                "TEST_LOCK_FILE in mode {mode}"
            );
        }
    }

    // #901: a `TEST_LOCK_FILE` the account or the secrets name does not move the run's test lock out of its task.
    #[tokio::test]
    async fn an_account_or_secret_test_lock_file_does_not_win_in_a_sandboxed_launch() {
        let account = launch_task_in_mode("full", "TEST_LOCK_FILE = \"/account/lock\"\n", "").await;
        let secret = launch_task_in_mode("full", "", "TEST_LOCK_FILE = \"/secret/lock\"\n").await;
        let account_lock = account.task_dir.join("tmp/.make.command.lck");
        let secret_lock = secret.task_dir.join("tmp/.make.command.lck");
        assert_eq!(env_value(&account.env, "TEST_LOCK_FILE"), account_lock.to_str());
        assert_eq!(env_value(&secret.env, "TEST_LOCK_FILE"), secret_lock.to_str());
    }

    // #901: the off mode keeps the machine's test lock: no private lock file is named.
    #[tokio::test]
    async fn an_off_launch_names_no_test_lock_file() {
        let launch = launch_task_in_mode("off", "", "").await;
        assert_eq!(env_value(&launch.env, "TEST_LOCK_FILE"), None);
    }
}
