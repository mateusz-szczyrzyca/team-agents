//! Unit tests for `wrap_process_spec` with and without `--cgroup` and `--rules`.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::{AbsolutePath, Config, EnvName, Language, Program, Secrets};
use agent_core::ids::Clock;
use agent_core::state::Timestamp;

use super::*;
use crate::clock::SharedClock;
use crate::harness_prompts::HarnessPrompts;
use crate::process::{ProcessSpec, Supervisor};
use crate::run::{EngineParts, RunTimings};
use crate::store::{Home, StateStore};

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> time::UtcDateTime {
        Timestamp::from_str("2026-12-18T10:00:00Z").expect("ts").as_utc()
    }
}

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
}

async fn make_parts(home_dir: &Path, bin_dir: &Path) -> EngineParts {
    let home = Home::new(&abs(home_dir));
    let store = Arc::new(StateStore::open(home).await.expect("open store"));
    let config = Config::from_toml_str("").expect("default config");
    let texts = HarnessPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .expect("prompts");
    EngineParts {
        store,
        texts: Arc::new(texts),
        config: Arc::new(config),
        secrets: Arc::new(Secrets::parse("", 0o600).expect("secrets")),
        supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nz")),
        clock: SharedClock::new(FixedClock),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(2),
            stop_grace: Duration::from_secs(2),
        },
        agent_binary_dir: abs(bin_dir),
    }
}

fn sample_spec(work_dir: &Path) -> ProcessSpec {
    let mut env = BTreeMap::new();
    env.insert(
        EnvName::from_str("DBUS_SESSION_BUS_ADDRESS").expect("env"),
        "unix:path=/tmp/bus".to_owned(),
    );
    ProcessSpec {
        program: Program::from_str("/usr/bin/fake-cli").expect("prog"),
        args: vec!["--flag".to_owned(), "val".to_owned()],
        env,
        remove: Vec::new(),
        working_dir: abs(work_dir),
        stdout_file: work_dir.join("out.log"),
        stderr_file: work_dir.join("err.log"),
    }
}

#[tokio::test]
async fn wrap_process_spec_with_full_sandbox_and_cgroup_chains_cgroup_then_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let parts = make_parts(dir.path(), &bin).await;
    let mut spec = sample_spec(dir.path());
    let rules = dir.path().join("sandbox-rules.json");
    let cgroup = dir.path().join("cg/runs/t1-r1");

    wrap_process_spec(&parts, Some(&rules), Some(&cgroup), &mut spec).expect("wrap");

    assert_eq!(spec.program.as_path(), bin.join("agent").as_path());
    assert_eq!(
        spec.args,
        vec![
            "sandbox-exec".to_owned(),
            "--cgroup".to_owned(),
            cgroup.to_str().expect("utf8").to_owned(),
            "--rules".to_owned(),
            rules.to_str().expect("utf8").to_owned(),
            "--".to_owned(),
            "/usr/bin/fake-cli".to_owned(),
            "--flag".to_owned(),
            "val".to_owned(),
        ]
    );
    assert!(
        !spec
            .env
            .contains_key(&EnvName::from_str("DBUS_SESSION_BUS_ADDRESS").expect("env")),
        "DBUS_SESSION_BUS_ADDRESS must be removed when sandbox rules are active"
    );
}

#[tokio::test]
async fn wrap_process_spec_with_sandbox_off_and_cgroup_wraps_cgroup_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let parts = make_parts(dir.path(), &bin).await;
    let mut spec = sample_spec(dir.path());
    let cgroup = dir.path().join("cg/runs/t1-r1");

    wrap_process_spec(&parts, None, Some(&cgroup), &mut spec).expect("wrap");

    assert_eq!(spec.program.as_path(), bin.join("agent").as_path());
    assert_eq!(
        spec.args,
        vec![
            "sandbox-exec".to_owned(),
            "--cgroup".to_owned(),
            cgroup.to_str().expect("utf8").to_owned(),
            "--".to_owned(),
            "/usr/bin/fake-cli".to_owned(),
            "--flag".to_owned(),
            "val".to_owned(),
        ]
    );
    assert!(
        spec.env
            .contains_key(&EnvName::from_str("DBUS_SESSION_BUS_ADDRESS").expect("env")),
        "sandbox-off cgroup wrap must not alter sandbox-only env stripping"
    );
}

#[tokio::test]
async fn wrap_process_spec_with_no_rules_and_no_cgroup_leaves_baseline_spec() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let parts = make_parts(dir.path(), &bin).await;
    let mut spec = sample_spec(dir.path());
    let original_program = spec.program.clone();
    let original_args = spec.args.clone();
    let original_env = spec.env.clone();

    wrap_process_spec(&parts, None, None, &mut spec).expect("wrap");

    assert_eq!(spec.program, original_program);
    assert_eq!(spec.args, original_args);
    assert_eq!(spec.env, original_env);
}

// R3: a run's temporary directory plus 64 bytes must stay within the 107-byte socket path limit; a path at the
// limit is accepted, and a longer one is refused with the path when the run is laid down.
#[tokio::test]
async fn a_temporary_dir_without_room_for_a_socket_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home_root = dir.path().join("agents-home");
    let bin_dir = dir.path().join("bin");
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(&worktree).expect("wt");
    let parts = make_parts(&home_root, &bin_dir).await;
    let task = agent_core::ids::TaskId::from_str("task-20261209-100000-a1b2").expect("task id");
    let job = RunJob {
        task,
        run: agent_core::ids::RunId::from_str("run-20261209-100000-r1r2").expect("run id"),
        cli: agent_core::kinds::CliKind::Claude,
        model: None,
        extra_args: agent_core::config::CliArgs::default(),
        mode: crate::run::RunMode::New {
            session_id: agent_core::cli::SessionId::from_str("sess-1").expect("session"),
        },
        prompt: "hello".to_owned(),
        working_dir: abs(&worktree),
        identity: crate::run::CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
        sandbox_profile: crate::run::SandboxProfile::Standard,
    };
    let task = job.task.as_str();
    let root_at_limit_len = 107 - 64 - 1 - task.len();
    let root_at_limit = PathBuf::from(format!("/{}", "r".repeat(root_at_limit_len - 1)));
    let at_limit = root_at_limit.join(task);
    assert_eq!(at_limit.as_os_str().len() + 64, 107);
    private_dirs_in(&parts, &job, &root_at_limit).expect("a temporary directory at the socket path limit is accepted");

    let root_over_limit = PathBuf::from(format!("/{}", "r".repeat(root_at_limit_len)));
    let expected = root_over_limit.join(task);
    let Err(err) = private_dirs_in(&parts, &job, &root_over_limit) else {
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

async fn make_full_sandbox_parts(home_dir: &Path, bin: &Path, claude_cfg: &Path) -> EngineParts {
    let home = Home::new(&abs(home_dir));
    let store = Arc::new(StateStore::open(home).await.expect("open store"));
    let config_toml = format!(
        r#"[sandbox]
mode = "full"

[tiers]
normal = ["test-claude-1"]

[accounts.a1]
owner = "test"
env = {{ CLAUDE_CONFIG_DIR = "{}" }}

[agents.test-claude-1]
cli = "claude"
account = "a1"
"#,
        claude_cfg.display()
    );
    let config = Config::from_toml_str(&config_toml).expect("full sandbox config");
    let texts = HarnessPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .expect("prompts");
    EngineParts {
        store,
        texts: Arc::new(texts),
        config: Arc::new(config),
        secrets: Arc::new(Secrets::parse("", 0o600).expect("secrets")),
        supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nz")),
        clock: SharedClock::new(FixedClock),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(2),
            stop_grace: Duration::from_secs(2),
        },
        agent_binary_dir: abs(bin),
    }
}

#[tokio::test]
async fn apply_sandbox_and_cgroup_with_git_full_mode_wraps_cgroup_and_excludes_cgroup_from_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home_dir = dir.path().join("home");
    let bin = dir.path().join("bin");
    let work = dir.path().join("work");
    let claude_cfg = dir.path().join("claude-cfg");
    let cgroup = dir.path().join("cg/runs/t1-r1");
    std::fs::create_dir_all(&work).expect("mkdir work");
    std::fs::create_dir_all(&claude_cfg).expect("mkdir claude cfg");
    std::fs::create_dir_all(&cgroup).expect("mkdir cgroup");

    let parts = make_full_sandbox_parts(&home_dir, &bin, &claude_cfg).await;

    let task = agent_core::ids::TaskId::from_str("task-20261218-100000-sbx1").expect("task");
    let run = agent_core::ids::RunId::from_str("run-20261218-100000-sbx1").expect("run");
    let identity = crate::run::CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None);
    let job = RunJob {
        sandbox_profile: crate::run::SandboxProfile::Standard,
        task: task.clone(),
        run,
        cli: agent_core::kinds::CliKind::Claude,
        model: None,
        extra_args: agent_core::config::CliArgs::try_from(Vec::<String>::new()).expect("args"),
        mode: crate::run::RunMode::New {
            session_id: agent_core::cli::SessionId::from_str("0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07").expect("sid"),
        },
        prompt: "say done".to_owned(),
        working_dir: abs(&work),
        identity: identity.clone(),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    };

    let mut spec = sample_spec(&work);
    spec.env.insert(
        EnvName::from_str("CLAUDE_CONFIG_DIR").expect("env"),
        claude_cfg.to_str().expect("utf8").to_owned(),
    );
    let git = crate::git::Git::new(abs(&work), identity);
    let kernel = KernelSupport::Landlock(crate::sandbox::LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: false,
        scopes: crate::sandbox::SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: false,
        },
    });

    let sandbox_ctx = SandboxRunContext {
        agent: agent_core::ids::AgentName::from_str("test-claude-1").expect("agent"),
        teammate_places: Vec::new(),
        repo_checkout: None,
        base_branch: None,
    };

    let _plan = apply_sandbox_and_cgroup_with_git(
        &parts,
        &job,
        &git,
        Some(&sandbox_ctx),
        Some(kernel),
        Some(&cgroup),
        &mut spec,
    )
    .await
    .expect("apply sandbox and cgroup in full mode");

    let rules_file = parts.store.home().sandbox_rules_file(&task);
    assert_eq!(spec.program.as_path(), bin.join("agent").as_path());
    assert_eq!(
        spec.args,
        vec![
            "sandbox-exec".to_owned(),
            "--cgroup".to_owned(),
            cgroup.to_str().expect("utf8").to_owned(),
            "--rules".to_owned(),
            rules_file.to_str().expect("utf8").to_owned(),
            "--".to_owned(),
            "/usr/bin/fake-cli".to_owned(),
            "--flag".to_owned(),
            "val".to_owned(),
        ]
    );
    let rules_json = std::fs::read_to_string(&rules_file).expect("read sandbox-rules.json");
    let rules: serde_json::Value = serde_json::from_str(&rules_json).expect("parse sandbox-rules.json");
    let writable = rules["writable"]
        .as_array()
        .expect("sandbox-rules.json has writable array");
    assert!(
        !writable.iter().any(|entry| {
            entry.as_str().is_some_and(|raw| {
                let p = Path::new(raw);
                p == cgroup || p == Path::new("/sys/fs/cgroup") || cgroup.starts_with(p)
            })
        }),
        "sandbox-rules.json must not grant write access to cgroup_dir or /sys/fs/cgroup: {writable:?}"
    );
}

#[tokio::test]
async fn sandbox_without_declared_resources_creates_no_resources_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home_dir = dir.path().join("home");
    let bin = dir.path().join("bin");
    let work = dir.path().join("work");
    let claude_cfg = dir.path().join("claude-cfg");
    std::fs::create_dir_all(&work).expect("mkdir work");
    std::fs::create_dir_all(&claude_cfg).expect("mkdir claude cfg");

    let parts = make_full_sandbox_parts(&home_dir, &bin, &claude_cfg).await;
    let task = agent_core::ids::TaskId::from_str("task-20261225-100000-nors").expect("task");
    let run = agent_core::ids::RunId::from_str("run-20261225-100000-nors").expect("run");
    let identity = crate::run::CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None);
    let job = RunJob {
        sandbox_profile: crate::run::SandboxProfile::Standard,
        task: task.clone(),
        run,
        cli: agent_core::kinds::CliKind::Claude,
        model: None,
        extra_args: agent_core::config::CliArgs::try_from(Vec::<String>::new()).expect("args"),
        mode: crate::run::RunMode::New {
            session_id: agent_core::cli::SessionId::from_str("0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a08").expect("sid"),
        },
        prompt: "say done".to_owned(),
        working_dir: abs(&work),
        identity: identity.clone(),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    };

    let mut spec = sample_spec(&work);
    spec.env.insert(
        EnvName::from_str("CLAUDE_CONFIG_DIR").expect("env"),
        claude_cfg.to_str().expect("utf8").to_owned(),
    );
    let git = crate::git::Git::new(abs(&work), identity);
    let kernel = KernelSupport::Landlock(crate::sandbox::LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: false,
        scopes: crate::sandbox::SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: false,
        },
    });
    let sandbox_ctx = SandboxRunContext {
        agent: agent_core::ids::AgentName::from_str("test-claude-1").expect("agent"),
        teammate_places: Vec::new(),
        repo_checkout: None,
        base_branch: None,
    };

    let _plan =
        apply_sandbox_and_cgroup_with_git(&parts, &job, &git, Some(&sandbox_ctx), Some(kernel), None, &mut spec)
            .await
            .expect("apply sandbox without declared resources");

    assert!(parts.store.home().sandbox_rules_file(&task).exists());
    assert!(
        !parts.store.home().root().join("resources").exists(),
        "a home without declared [resources] must not create AGENTS_HOME/resources/"
    );
}

mod reader_tests;
