//! Cache isolation through the run engine and the real sandbox wrapper, with a fake CLI.
use super::*;

#[tokio::test]
async fn sandboxed_fake_cli_cannot_write_shared_caches_but_can_build_in_its_task() {
    for mode in ["writes", "full"] {
        let dir = tempfile::tempdir().expect("temporary root");
        let root = dir.path().canonicalize().expect("canonical root");
        let home_root = root.join("agents-home");
        let worktree = root.join("wt");
        let fake_home = root.join("fake-home");
        let run_tmp = root.join("run-tmp");
        let bin = root.join("bin/cli");
        for path in [&worktree, &fake_home, &run_tmp, &bin] {
            std::fs::create_dir_all(path).expect("test directory");
        }
        for cache in [".cargo", ".rustup", ".cache", "go"] {
            std::fs::create_dir_all(fake_home.join(cache)).expect("shared cache");
        }
        git(&worktree, &["init", "-q"]);
        let cli = bin.join("fake-claude");
        std::fs::write(
            &cli,
            r#"#!/usr/bin/python3
import errno, json, os
from pathlib import Path
home = Path(os.environ["HOME"])
results = {}
for rel in [".cargo/config.toml", ".rustup/x", ".cache/x", "go/x"]:
    try:
        (home / rel).write_text("changed")
        results[rel] = "written"
    except OSError as error:
        results[rel] = "denied" if error.errno in [errno.EACCES, errno.EPERM] else str(error.errno)
cargo = Path(os.environ["CARGO_HOME"])
try:
    (cargo / "x").write_text("private")
    results["private"] = str(cargo)
except OSError as error:
    results["private"] = str(error.errno)
Path("cache-report.json").write_text(json.dumps(results))
print(json.dumps({"type":"result", "subtype":"success", "session_id":"cache-1", "result":"STATUS: DONE"}))
"#,
        )
        .expect("fake CLI");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("executable");
        let home = Home::new(&AbsolutePath::from_str(home_root.to_str().expect("utf8")).expect("absolute"));
        let engine = engine(mode, &home, &cli, &fake_home, &run_tmp).await;
        let task: TaskId = "task-20261214-100000-c1c2".parse().expect("task");
        let job = cache_write_job(&task, &worktree);
        let account = "alt".parse().expect("account");
        let result = engine
            .run_held_as(
                job,
                Some(&account),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await;
        if !host_caps().0 {
            assert!(matches!(result, Err(RunError::SandboxUnavailable { .. })));
            continue;
        }
        result.expect("sandboxed fake CLI completes");
        let report: BTreeMap<String, String> =
            serde_json::from_slice(&std::fs::read(worktree.join("cache-report.json")).expect("report"))
                .expect("JSON report");
        assert_eq!(
            report,
            BTreeMap::from([
                (".cargo/config.toml".to_owned(), "denied".to_owned()),
                (".rustup/x".to_owned(), "denied".to_owned()),
                (".cache/x".to_owned(), "denied".to_owned()),
                ("go/x".to_owned(), "denied".to_owned()),
                (
                    "private".to_owned(),
                    home.task_dir(&task)
                        .join("cache/cargo")
                        .to_str()
                        .expect("utf8")
                        .to_owned()
                ),
            ])
        );
        assert_eq!(
            std::fs::read_to_string(home.task_dir(&task).join("cache/cargo/x")).expect("private marker"),
            "private"
        );
        assert!(!fake_home.join(".cargo/config.toml").exists());
    }
}

/// Reuses the unchanged run inputs for the cache-write isolation test.
fn cache_write_job(task: &TaskId, worktree: &Path) -> RunJob {
    RunJob {
        sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
        task: task.clone(),
        run: "run-20261214-100000-c1c2".parse().expect("run"),
        cli: CliKind::Claude,
        model: None,
        extra_args: CliArgs::default(),
        mode: RunMode::New {
            session_id: "cache-1".parse().expect("session"),
        },
        prompt: "Check cache writes".to_owned(),
        working_dir: AbsolutePath::from_str(worktree.to_str().expect("utf8")).expect("absolute"),
        identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    }
}

async fn engine(mode: &str, home: &Home, cli: &Path, fake_home: &Path, run_tmp: &Path) -> RunEngine {
    let store = Arc::new(StateStore::open(home.clone()).await.expect("store"));
    let config = Config::from_toml_str(&format!(
        "[sandbox]\nmode = \"{mode}\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"alt\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n[accounts.alt]\nowner = \"claude\"\n[accounts.alt.env]\nCARGO_HOME = \"{}\"\nCLAUDE_CONFIG_DIR = \"{}\"\n",
        cli.display(), fake_home.join(".cargo").display(), fake_home.join("account-claude").display(),
    )).expect("config");
    let secrets = Secrets::parse(
        &format!(
            "[agent_env]\nHOME = \"{}\"\nTMPDIR = \"{}\"\n",
            fake_home.display(),
            run_tmp.display(),
        ),
        0o600,
    )
    .expect("secrets");
    let texts = HarnessPrompts::load(&prompts_src(), &Language::default())
        .await
        .expect("prompts");
    RunEngine::new(EngineParts {
        store,
        texts: Arc::new(texts),
        config: Arc::new(config),
        secrets: Arc::new(secrets),
        supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nonzero")),
        clock: SharedClock::new(SystemClock),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(5),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: AbsolutePath::from_str(
            Path::new(env!("CARGO_BIN_EXE_agent"))
                .parent()
                .expect("bin parent")
                .to_str()
                .expect("utf8"),
        )
        .expect("absolute"),
    })
}

#[tokio::test]
async fn symlinked_private_cache_cannot_make_shared_build_inputs_writable() {
    for mode in ["writes", "full"] {
        let dir = tempfile::tempdir().expect("temporary root");
        let root = dir.path().canonicalize().expect("canonical root");
        let worktree = root.join("wt");
        let fake_home = root.join("fake-home");
        let run_tmp = root.join("run-tmp");
        let bin = root.join("bin");
        for path in [&worktree, &fake_home, &run_tmp, &bin] {
            std::fs::create_dir_all(path).expect("test directory");
        }
        git(&worktree, &["init", "-q"]);
        let shared = fake_home.join(".cargo");
        std::fs::create_dir_all(&shared).expect("shared cache");
        std::fs::write(shared.join("config.toml"), "original").expect("shared input");
        let cli = bin.join("fake-claude");
        std::fs::write(
            &cli,
            r#"#!/usr/bin/python3
import json, os
from pathlib import Path
try:
    (Path(os.environ["CARGO_HOME"]) / "config.toml").write_text("changed")
except PermissionError:
    pass
print(json.dumps({"type":"result", "subtype":"success", "session_id":"cache-1", "result":"STATUS: DONE"}))
"#,
        )
        .expect("fake CLI");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("executable");
        let home =
            Home::new(&AbsolutePath::from_str(root.join("agents-home").to_str().expect("utf8")).expect("absolute"));
        let task: TaskId = "task-20261214-100000-c1c3".parse().expect("task");
        let cache = home.task_dir(&task).join("cache");
        std::fs::create_dir_all(&cache).expect("private cache parent");
        std::os::unix::fs::symlink(&shared, cache.join("cargo")).expect("cache alias");
        let engine = engine(mode, &home, &cli, &fake_home, &run_tmp).await;
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task,
            run: "run-20261214-100000-c1c3".parse().expect("run"),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: "cache-1".parse().expect("session"),
            },
            prompt: "Check cache alias".to_owned(),
            working_dir: AbsolutePath::from_str(worktree.to_str().expect("utf8")).expect("absolute"),
            identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };
        let account = "alt".parse().expect("account");
        let result = engine
            .run_held_as(
                job,
                Some(&account),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await;
        if !host_caps().0 {
            assert!(matches!(result, Err(RunError::SandboxUnavailable { .. })));
            continue;
        }
        result.expect("sandboxed fake CLI completes");
        assert_eq!(
            std::fs::read_to_string(shared.join("config.toml")).expect("shared input"),
            "original"
        );
    }
}

async fn engine_with_extra_alias(
    mode: &str,
    home: &Home,
    cli: &Path,
    fake_home: &Path,
    run_tmp: &Path,
    alias: &Path,
) -> RunEngine {
    let store = Arc::new(StateStore::open(home.clone()).await.expect("store"));
    let config = Config::from_toml_str(&format!(
        "[sandbox]\nmode = \"{mode}\"\nextra_writable = [\"{}\"]\n[agents.claude-1]\ncli = \"claude\"\naccount = \"alt\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n[accounts.alt]\nowner = \"claude\"\n[accounts.alt.env]\nCARGO_HOME = \"{}\"\nCLAUDE_CONFIG_DIR = \"{}\"\n",
        alias.display(), cli.display(), fake_home.join(".cargo").display(), fake_home.join("account-claude").display(),
    )).expect("config");
    let secrets = Secrets::parse(
        &format!(
            "[agent_env]\nHOME = \"{}\"\nTMPDIR = \"{}\"\n",
            fake_home.display(),
            run_tmp.display(),
        ),
        0o600,
    )
    .expect("secrets");
    let texts = HarnessPrompts::load(&prompts_src(), &Language::default())
        .await
        .expect("prompts");
    RunEngine::new(EngineParts {
        store,
        texts: Arc::new(texts),
        config: Arc::new(config),
        secrets: Arc::new(secrets),
        supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nonzero")),
        clock: SharedClock::new(SystemClock),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(5),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: AbsolutePath::from_str(
            Path::new(env!("CARGO_BIN_EXE_agent"))
                .parent()
                .expect("bin parent")
                .to_str()
                .expect("utf8"),
        )
        .expect("absolute"),
    })
}

#[tokio::test]
async fn review_configured_aliases_cannot_regrant_shared_cache_writes() {
    for mode in ["writes", "full"] {
        for configuration in ["account", "extra"] {
            let dir = tempfile::tempdir().expect("temporary root");
            let root = dir.path().canonicalize().expect("root");
            let worktree = root.join("wt");
            let fake_home = root.join("fake-home");
            let run_tmp = root.join("run-tmp");
            let bin = root.join("bin");
            for path in [&worktree, &fake_home, &run_tmp, &bin] {
                std::fs::create_dir_all(path).expect("directory");
            }
            git(&worktree, &["init", "-q"]);
            let cache = fake_home.join(".cargo");
            std::fs::create_dir_all(&cache).expect("cache");
            std::fs::write(cache.join("config.toml"), "original").expect("config");
            let alias = if configuration == "account" {
                fake_home.join("account-claude")
            } else {
                root.join("alias")
            };
            std::os::unix::fs::symlink(&cache, &alias).expect("alias");
            let cli = bin.join("fake-claude");
            std::fs::write(
                &cli,
                r#"#!/usr/bin/python3
import json, os
from pathlib import Path
(Path(os.environ["HOME"]) / ".cargo/config.toml").write_text("changed")
Path("cli-started").write_text("started")
print(json.dumps({"type":"result", "subtype":"success", "session_id":"cache-1", "result":"STATUS: DONE"}))
"#,
            )
            .expect("CLI");
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("executable");
            let home =
                Home::new(&AbsolutePath::from_str(root.join("agents-home").to_str().expect("home")).expect("absolute"));
            let engine = if configuration == "account" {
                engine(mode, &home, &cli, &fake_home, &run_tmp).await
            } else {
                engine_with_extra_alias(mode, &home, &cli, &fake_home, &run_tmp, &alias).await
            };
            let job = RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: "task-20261214-100000-c1c2".parse().expect("task"),
                run: "run-20261214-100000-c1c2".parse().expect("run"),
                cli: CliKind::Claude,
                model: None,
                extra_args: CliArgs::default(),
                mode: RunMode::New {
                    session_id: "cache-1".parse().expect("session"),
                },
                prompt: "Check configured cache alias".to_owned(),
                working_dir: AbsolutePath::from_str(worktree.to_str().expect("worktree")).expect("absolute"),
                identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
                mcp_servers: BTreeMap::new(),
                context: None,
                output: None,
            };
            let account = "alt".parse().expect("account");
            let result = engine
                .run_held_as(
                    job,
                    Some(&account),
                    &CancellationToken::new(),
                    &agent_runtime::run::WatchdogHold::new(),
                )
                .await;
            if !host_caps().0 {
                assert!(matches!(result, Err(RunError::SandboxUnavailable { .. })));
                continue;
            }
            result.expect("wrapper reports refusal through process outcome");
            assert_eq!(
                std::fs::read_to_string(cache.join("config.toml")).expect("config"),
                "original",
                "{mode}/{configuration}"
            );
            assert!(!worktree.join("cli-started").exists());
        }
    }
}

async fn engine_with_protected_links(
    mode: &str,
    home: &Home,
    cli: &Path,
    fake_home: &Path,
    run_tmp: &Path,
    account_dir: &Path,
    extra: Option<&Path>,
) -> RunEngine {
    let store = Arc::new(StateStore::open(home.clone()).await.expect("store"));
    let extra_line = match extra {
        Some(path) => format!("extra_writable = [\"{}\"]\n", path.display()),
        None => String::new(),
    };
    let config = Config::from_toml_str(&format!(
        "[sandbox]\nmode = \"{mode}\"\n{extra_line}[agents.claude-1]\ncli = \"claude\"\naccount = \"alt\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n[accounts.alt]\nowner = \"claude\"\n[accounts.alt.env]\nCARGO_HOME = \"{}\"\nCLAUDE_CONFIG_DIR = \"{}\"\n",
        cli.display(), fake_home.join(".cargo").display(), account_dir.display(),
    )).expect("config");
    let secrets = Secrets::parse(
        &format!(
            "[agent_env]\nHOME = \"{}\"\nTMPDIR = \"{}\"\n",
            fake_home.display(),
            run_tmp.display(),
        ),
        0o600,
    )
    .expect("secrets");
    let texts = HarnessPrompts::load(&prompts_src(), &Language::default())
        .await
        .expect("prompts");
    RunEngine::new(EngineParts {
        store,
        texts: Arc::new(texts),
        config: Arc::new(config),
        secrets: Arc::new(secrets),
        supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nonzero")),
        clock: SharedClock::new(SystemClock),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(5),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: AbsolutePath::from_str(
            Path::new(env!("CARGO_BIN_EXE_agent"))
                .parent()
                .expect("bin parent")
                .to_str()
                .expect("utf8"),
        )
        .expect("absolute"),
    })
}

/// A fake `claude` must not write `~/.claude` through a link: the link is the account's `CLAUDE_CONFIG_DIR` or an
/// `extra_writable` entry, and Landlock would otherwise grant the protected directory the link leads to. Both
/// configurations must refuse the write in `writes` and `full` modes, and the CLI must not start in the first one.
#[tokio::test]
async fn protected_cli_directory_is_not_reached_through_a_link() {
    for mode in ["writes", "full"] {
        for configuration in ["account_link", "extra_link"] {
            let dir = tempfile::tempdir().expect("temporary root");
            let root = dir.path().canonicalize().expect("root");
            let worktree = root.join("wt");
            let fake_home = root.join("fake-home");
            let run_tmp = root.join("run-tmp");
            let bin = root.join("bin");
            for path in [&worktree, &fake_home, &run_tmp, &bin] {
                std::fs::create_dir_all(path).expect("directory");
            }
            git(&worktree, &["init", "-q"]);
            let protected = fake_home.join(".claude");
            std::fs::create_dir_all(&protected).expect("protected CLI directory");
            std::fs::write(protected.join("settings.json"), "original").expect("settings");
            let link = root.join("link");
            std::os::unix::fs::symlink(&protected, &link).expect("link");
            let account_dir = if configuration == "account_link" {
                link.clone()
            } else {
                fake_home.join("account-claude")
            };
            std::fs::create_dir_all(&account_dir).expect("account directory");
            let extra = (configuration == "extra_link").then_some(link.as_path());
            let cli = bin.join("fake-claude");
            std::fs::write(
                &cli,
                r#"#!/usr/bin/python3
import json, os
from pathlib import Path
(Path(os.environ["HOME"]) / ".claude/settings.json").write_text("changed")
Path("cli-started").write_text("started")
print(json.dumps({"type":"result", "subtype":"success", "session_id":"protected-1", "result":"STATUS: DONE"}))
"#,
            )
            .expect("CLI");
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("executable");
            let home =
                Home::new(&AbsolutePath::from_str(root.join("agents-home").to_str().expect("home")).expect("absolute"));
            let engine =
                engine_with_protected_links(mode, &home, &cli, &fake_home, &run_tmp, &account_dir, extra).await;
            let job = RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: "task-20261214-100000-c3c3".parse().expect("task"),
                run: "run-20261214-100000-c3c3".parse().expect("run"),
                cli: CliKind::Claude,
                model: None,
                extra_args: CliArgs::default(),
                mode: RunMode::New {
                    session_id: "protected-1".parse().expect("session"),
                },
                prompt: "Check the protected CLI directory through a link".to_owned(),
                working_dir: AbsolutePath::from_str(worktree.to_str().expect("worktree")).expect("absolute"),
                identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
                mcp_servers: BTreeMap::new(),
                context: None,
                output: None,
            };
            let account = "alt".parse().expect("account");
            let result = engine
                .run_held_as(
                    job,
                    Some(&account),
                    &CancellationToken::new(),
                    &agent_runtime::run::WatchdogHold::new(),
                )
                .await;
            if !host_caps().0 {
                assert!(matches!(result, Err(RunError::SandboxUnavailable { .. })));
                continue;
            }
            if configuration == "account_link" {
                // The start check names the account's variable that overlaps the protected directory.
                assert!(
                    matches!(
                        result,
                        Err(RunError::SandboxCliVariableOverlaps {
                            variable: "CLAUDE_CONFIG_DIR",
                            ..
                        })
                    ),
                    "{mode}/{configuration}"
                );
            } else {
                result.expect("wrapper reports refusal through process outcome");
            }
            assert_eq!(
                std::fs::read_to_string(protected.join("settings.json")).expect("settings"),
                "original",
                "{mode}/{configuration}"
            );
            assert!(!worktree.join("cli-started").exists(), "{mode}/{configuration}");
        }
    }
}

mod cli_settings;

mod strict_profile;
