//! Table-driven unit tests for the pure [`sandbox_rules`] builder and its forbidden-path invariants.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;

use crate::sandbox::{cli_socket_dir, cli_socket_root, cli_socket_root_in};

use crate::config::{AbsolutePath, EnvName, SandboxMode, SandboxPath};
use crate::ids::{AgentName, SupervisorName};
use crate::kinds::CliKind;
use crate::sandbox::{
    AgentSandboxConfig, RunEnvironment, SANDBOX_RULES_VERSION, SandboxRules, SandboxScope, TaskPlaces, TeammatePlaces,
    sandbox_rules, supervisor_rules,
};

fn abs(path: &str) -> AbsolutePath {
    AbsolutePath::from_str(path).expect("valid absolute test path")
}

fn spath(path: &str) -> SandboxPath {
    SandboxPath::from_str(path).expect("valid sandbox path")
}

fn env_key(name: &str) -> EnvName {
    EnvName::from_str(name).expect("valid env name")
}

fn base_env() -> RunEnvironment {
    RunEnvironment {
        home: abs("/home/dev"),
        agents_home: abs("/home/dev/agents-home"),
        temp_dir: abs("/tmp"),
        path_dirs: vec![abs("/usr/local/bin"), abs("/home/dev/.local/bin")],
        resolved_binaries: vec![
            abs("/home/dev/.local/share/claude/versions/2.1.0/claude"),
            abs("/usr/bin/agentbus"),
            abs("/bin/sh"),
        ],
    }
}

fn base_task() -> TaskPlaces {
    TaskPlaces {
        worktree: Some(abs("/home/dev/agents-home/worktrees/team-agents/task-a")),
        task_dir: abs("/home/dev/agents-home/tasks/task-a"),
        git_common_dir: Some(abs("/home/dev/repos/team-agents/.git")),
        git_worktree_dir: Some(abs("/home/dev/repos/team-agents/.git/worktrees/task-a")),
        repo_checkout: Some(abs("/home/dev/repos/team-agents")),
        agent: Some(AgentName::from_str("agent-a").expect("valid agent name")),
        bus_dir: abs("/home/dev/agents-home/bus"),
        teammate_places: Vec::new(),
        teammate_entries: Vec::new(),
    }
}

fn base_agent(cli: CliKind, mode: SandboxMode) -> AgentSandboxConfig {
    AgentSandboxConfig {
        cli,
        mode,
        extra_writable: vec![spath("/opt/extra-w"), spath("~/extra-w")],
        extra_readable: vec![spath("/srv/extra-r"), spath("~/extra-r")],
        account_env: BTreeMap::new(),
        signing_key: Some(abs("/home/dev/.ssh/signing")),
    }
}

fn contains_path(list: &[AbsolutePath], target: &str) -> bool {
    let target = Path::new(target);
    list.iter().any(|p| p.as_path() == target)
}

fn assert_all_present(list: &[AbsolutePath], expected: &[&str], label: &str) {
    for path in expected {
        assert!(contains_path(list, path), "expected {path} in {label}, got: {list:?}");
    }
}

fn assert_none_present(list: &[AbsolutePath], forbidden: &[&str], label: &str) {
    for path in forbidden {
        assert!(
            !contains_path(list, path),
            "did not expect {path} in {label}, got: {list:?}"
        );
    }
}

#[test]
fn off_mode_returns_none() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Off),
        &base_env(),
    );
    assert_eq!(rules, None);
}

#[test]
fn writes_mode_includes_all_writable_places_and_no_readable_list() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Writes),
        &base_env(),
    )
    .expect("writes mode yields rules");

    assert_eq!(rules.version(), SANDBOX_RULES_VERSION);
    assert_eq!(rules.readable(), None);
    assert_eq!(rules.scopes(), &[SandboxScope::Signals, SandboxScope::AbstractSockets]);

    assert_all_present(
        rules.writable(),
        &[
            "/home/dev/agents-home/worktrees/team-agents/task-a",
            "/home/dev/agents-home/tasks/task-a",
            "/home/dev/repos/team-agents/.git/objects",
            "/home/dev/repos/team-agents/.git/refs/heads/agents/agent-a",
            "/home/dev/repos/team-agents/.git/logs/refs/heads/agents/agent-a",
            "/home/dev/repos/team-agents/.git/worktrees/task-a",
            "/home/dev/agents-home/bus",
            {
                assert_none_present(
                    rules.writable(),
                    &[
                        "/home/dev/.cargo",
                        "/home/dev/.rustup",
                        "/home/dev/go",
                        "/home/dev/.cache",
                    ],
                    "shared caches",
                );
                for relative in ["cargo", "go", "go/pkg/mod", "go-build", "xdg"] {
                    let cache = Path::new("/home/dev/agents-home/tasks/task-a/cache").join(relative);
                    assert!(
                        rules.writable().iter().any(|grant| cache.starts_with(grant.as_path())),
                        "private cache {cache:?} must be writable"
                    );
                }
                "/home/dev/agents-home/tasks/task-a"
            },
            "/dev/null",
            "/dev/tty",
            "/dev/pts",
            "/dev/ptmx",
            "/opt/extra-w",
            "/home/dev/extra-w",
        ],
        "writes.writable",
    );
    // A Claude agent without CLAUDE_CONFIG_DIR gets no CLI directory: its start is refused by the runtime.
    assert_none_present(
        rules.writable(),
        &["/home/dev/.claude", "/home/dev/.claude.json"],
        "writes.default claude directory",
    );

    // Git common dir top level, config, hooks, and info must never be writable; refs, logs and packed-refs.d are
    // writable only for the agent's own branches (see `writes_grant_only_the_agents_own_branch_directories`).
    assert_none_present(
        rules.writable(),
        &[
            "/home/dev/repos/team-agents/.git/refs",
            "/home/dev/repos/team-agents/.git/logs",
            "/home/dev/repos/team-agents/.git/packed-refs.d",
            "/home/dev/repos/team-agents/.git",
            "/home/dev/repos/team-agents/.git/config",
            "/home/dev/repos/team-agents/.git/hooks",
            "/home/dev/repos/team-agents/.git/info",
        ],
        "writes.writable",
    );

    // JSON contract check for writes mode.
    let json: serde_json::Value = serde_json::to_value(&rules).expect("serialize rules");
    assert_eq!(json["version"], 1);
    assert!(json["readable"].is_null(), "writes readable must be JSON null");
    assert_eq!(json["scopes"], serde_json::json!(["signals", "abstract_sockets"]));
}

#[test]
fn full_mode_includes_system_path_binaries_git_common_signing_key_and_agents_home_files() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Full),
        &base_env(),
    )
    .expect("full mode yields rules");

    assert_eq!(rules.version(), SANDBOX_RULES_VERSION);
    assert_eq!(
        rules.scopes(),
        &[
            SandboxScope::Signals,
            SandboxScope::AbstractSockets,
            SandboxScope::UnixPaths,
        ]
    );
    let readable = rules.readable().expect("full mode has readable list");

    assert_all_present(
        readable,
        &[
            // System directories.
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib32",
            "/lib64",
            "/libx32",
            "/etc",
            "/opt",
            "/proc",
            "/sys",
            "/dev",
            // `/run` itself is not granted: it encloses `/run/secrets` and `/run/user`, so its
            // useful subdirectories are listed instead.
            "/run/systemd",
            "/run/resolvconf",
            "/run/NetworkManager",
            "/run/dbus",
            "/run/lock",
            "/var",
            "/snap",
            // Git common dir as a whole is read-only in full mode.
            "/home/dev/repos/team-agents/.git",
            // Run PATH directories.
            "/usr/local/bin",
            "/home/dev/.local/bin",
            // Resolved binary directory AND its parent.
            "/home/dev/.local/share/claude/versions/2.1.0",
            "/home/dev/.local/share/claude/versions",
            "/usr/bin",
            // Signing key and its .pub (exempt from ~/.ssh protection).
            "/home/dev/.ssh/signing",
            "/home/dev/.ssh/signing.pub",
            // Entries of AGENTS_HOME read by in-run commands.
            "/home/dev/agents-home/run-config",
            "/home/dev/agents-home/agent.sock",
            "/home/dev/agents-home/prompts",
            // extra_readable (absolute and ~).
            "/srv/extra-r",
            "/home/dev/extra-r",
        ],
        "full.readable",
    );

    // Parent of /bin/sh is /bin (allowed), grandparent is / (must NOT be added!).
    assert_none_present(readable, &["/", "/home/dev/.ssh"], "full.readable");

    let json: serde_json::Value = serde_json::to_value(&rules).expect("serialize rules");
    assert_eq!(json["version"], 1);
    assert!(json["readable"].is_array());
    assert_eq!(
        json["scopes"],
        serde_json::json!(["signals", "abstract_sockets", "unix_paths"])
    );
}

#[test]
fn the_run_config_directory_is_readable_and_agents_toml_is_not() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Full),
        &base_env(),
    )
    .expect("full mode yields rules");
    let readable = rules.readable().expect("full mode has readable list");

    assert_all_present(readable, &["/home/dev/agents-home/run-config"], "full.readable");
    assert_none_present(readable, &["/home/dev/agents-home/agents.toml"], "full.readable");
}

#[test]
fn full_mode_grants_run_subdirectories_but_not_run_run_secrets_or_run_user() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Full),
        &base_env(),
    )
    .expect("full mode yields rules");

    let readable = rules.readable().expect("full mode has readable list");
    // The useful subdirectories of `/run` stay readable so name resolution works
    // (`/etc/resolv.conf` points at `/run/systemd/resolve`).
    assert_all_present(
        readable,
        &[
            "/run/systemd",
            "/run/resolvconf",
            "/run/NetworkManager",
            "/run/dbus",
            "/run/lock",
        ],
        "full.readable",
    );
    // `/run` as a whole is never granted: it encloses `/run/secrets` (the mounted git token) and
    // `/run/user` (which can hold registry credentials).
    assert_none_present(readable, &["/run", "/run/secrets", "/run/user"], "full.readable");
    assert_none_present(
        rules.writable(),
        &["/run", "/run/secrets", "/run/user"],
        "full.writable",
    );
}

#[test]
fn full_mode_never_grants_run_secrets_reached_through_extras() {
    let forbidden: &[&str] = &["/run", "/run/secrets", "/run/secrets/team-agents-gh-token"];
    let mut agent = base_agent(CliKind::Claude, SandboxMode::Full);
    agent.extra_readable = forbidden.iter().map(|p| spath(p)).collect();
    agent.extra_writable = forbidden.iter().map(|p| spath(p)).collect();

    let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("full rules");

    assert_none_present(rules.readable().expect("full readable"), forbidden, "readable");
    assert_none_present(rules.writable(), forbidden, "writable");
}

#[test]
fn cli_directories_follow_cli_kind_and_account_env_overrides() {
    type CliCase<'a> = (CliKind, &'a [(&'a str, &'a str)], &'a [&'a str], &'a [&'a str]);
    let cases: &[CliCase<'_>] = &[
        (
            CliKind::Claude,
            &[],
            &[],
            &[
                "/home/dev/.claude",
                "/home/dev/.claude.json",
                "/home/dev/.codex",
                "/home/dev/.gemini",
                "/home/dev/.opencode",
            ],
        ),
        (
            CliKind::Claude,
            &[("CLAUDE_CONFIG_DIR", "/home/dev/.claude-comp")],
            &["/home/dev/.claude-comp"],
            &["/home/dev/.claude"],
        ),
        (
            CliKind::Codex,
            &[],
            &[],
            &["/home/dev/.codex", "/home/dev/.claude", "/home/dev/.gemini"],
        ),
        (
            CliKind::Codex,
            &[("CODEX_HOME", "/home/dev/.codex-second")],
            &["/home/dev/.codex-second"],
            &["/home/dev/.codex"],
        ),
        (
            CliKind::Gemini,
            &[],
            &["/home/dev/.gemini"],
            &["/home/dev/.claude", "/home/dev/.codex"],
        ),
        (
            CliKind::Gemini,
            &[("GEMINI_CLI_HOME", "/home/dev/.gemini-alt")],
            &["/home/dev/.gemini"],
            &["/home/dev/.gemini-alt"],
        ),
        (
            CliKind::Opencode,
            &[],
            &[],
            &[
                "/home/dev/.config/opencode",
                "/home/dev/.local/share/opencode",
                "/home/dev/.local/state/opencode",
                "/home/dev/.opencode",
                "/home/dev/.claude",
                "/home/dev/.codex",
                "/home/dev/.config",
            ],
        ),
        (
            CliKind::Opencode,
            &[
                ("XDG_CONFIG_HOME", "/home/dev/.alt-cfg"),
                ("XDG_DATA_HOME", "/home/dev/.alt-data"),
                ("XDG_STATE_HOME", "/home/dev/.alt-state"),
                ("OPENCODE_CONFIG_DIR", "/home/dev/.alt-oc"),
            ],
            &[
                "/home/dev/.alt-cfg/opencode",
                "/home/dev/.alt-data/opencode",
                "/home/dev/.alt-state/opencode",
                "/home/dev/.alt-oc",
            ],
            &[
                "/home/dev/.config/opencode",
                "/home/dev/.local/share/opencode",
                "/home/dev/.local/state/opencode",
                "/home/dev/.opencode",
            ],
        ),
    ];

    for (cli, env_pairs, expected, absent) in cases {
        let mut agent = base_agent(*cli, SandboxMode::Writes);
        agent.account_env = env_pairs.iter().map(|(k, v)| (env_key(k), (*v).to_owned())).collect();
        let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("writes rules");
        assert_all_present(rules.writable(), expected, &format!("{cli:?} writable"));
        assert_none_present(rules.writable(), absent, &format!("{cli:?} absent"));
    }
}

#[test]
fn team_and_reviewer_and_worker_teammate_places_are_read_only_in_full_mode() {
    let mate = TeammatePlaces {
        task_dir: abs("/home/dev/agents-home/tasks/task-b"),
        worktree: Some(abs("/home/dev/agents-home/worktrees/team-agents/task-b")),
    };

    // Solo task: no teammates.
    let solo_rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Codex, SandboxMode::Full),
        &base_env(),
    )
    .expect("solo rules");
    let solo_read = solo_rules.readable().expect("full readable");
    assert_none_present(
        solo_read,
        &[
            "/home/dev/agents-home/tasks/task-b",
            "/home/dev/agents-home/worktrees/team-agents/task-b",
        ],
        "solo readable",
    );

    // Reviewer (no own worktree) reading a team member's task dir and worktree.
    let mut reviewer_task = base_task();
    reviewer_task.worktree = None;
    reviewer_task.git_common_dir = None;
    reviewer_task.git_worktree_dir = None;
    reviewer_task.teammate_places = vec![mate.clone()];
    reviewer_task.teammate_entries = vec![abs("/home/dev/agents-home/tasks/task-b/split-proposal-1.json")];

    let reviewer_rules = sandbox_rules(
        &reviewer_task,
        &base_agent(CliKind::Gemini, SandboxMode::Full),
        &base_env(),
    )
    .expect("reviewer rules");
    let rev_read = reviewer_rules.readable().expect("full readable");
    assert_all_present(
        rev_read,
        &[
            "/home/dev/agents-home/tasks/task-b/split-proposal-1.json",
            "/home/dev/agents-home/worktrees/team-agents/task-b",
        ],
        "reviewer readable",
    );
    assert_eq!(
        grants_covering(rev_read, "/home/dev/agents-home/tasks/task-b/tmp"),
        Vec::<String>::new(),
        "no readable grant covers a teammate's tmp"
    );
    assert_eq!(
        grants_covering(rev_read, "/home/dev/agents-home/tasks/task-b/cache"),
        Vec::<String>::new(),
        "no readable grant covers a teammate's cache"
    );
    assert_none_present(
        reviewer_rules.writable(),
        &[
            "/home/dev/agents-home/tasks/task-b",
            "/home/dev/agents-home/worktrees/team-agents/task-b",
        ],
        "reviewer writable",
    );

    // Pool worker with requester's places passed in teammate_places.
    let mut worker_task = base_task();
    worker_task.teammate_places = vec![mate];
    worker_task.teammate_entries = vec![abs("/home/dev/agents-home/tasks/task-b/split-proposal-1.json")];
    let worker_rules = sandbox_rules(
        &worker_task,
        &base_agent(CliKind::Opencode, SandboxMode::Full),
        &base_env(),
    )
    .expect("worker rules");
    let worker_read = worker_rules.readable().expect("full readable");
    assert_all_present(
        worker_read,
        &[
            "/home/dev/agents-home/tasks/task-b/split-proposal-1.json",
            "/home/dev/agents-home/worktrees/team-agents/task-b",
        ],
        "worker readable",
    );
    assert_eq!(
        grants_covering(worker_read, "/home/dev/agents-home/tasks/task-b/tmp"),
        Vec::<String>::new(),
        "no readable grant covers a teammate's tmp"
    );
    assert_eq!(
        grants_covering(worker_read, "/home/dev/agents-home/tasks/task-b/cache"),
        Vec::<String>::new(),
        "no readable grant covers a teammate's cache"
    );
    assert_none_present(
        worker_rules.writable(),
        &[
            "/home/dev/agents-home/tasks/task-b",
            "/home/dev/agents-home/worktrees/team-agents/task-b",
        ],
        "worker writable",
    );
}

/// The grants of `list` that cover `target`: equal to it or one of its ancestors.
fn grants_covering(list: &[AbsolutePath], target: &str) -> Vec<String> {
    let target = Path::new(target);
    list.iter()
        .filter(|grant| target.starts_with(grant.as_path()))
        .map(|grant| grant.as_path().display().to_string())
        .collect()
}

#[test]
fn full_mode_teammate_grants_its_entries_and_never_its_tmp_or_cache() {
    let mut reviewer_task = base_task();
    reviewer_task.worktree = None;
    reviewer_task.git_common_dir = None;
    reviewer_task.git_worktree_dir = None;
    reviewer_task.teammate_places = vec![
        TeammatePlaces {
            task_dir: abs("/home/dev/agents-home/tasks/task-b"),
            worktree: Some(abs("/home/dev/agents-home/worktrees/team-agents/task-b")),
        },
        TeammatePlaces {
            task_dir: abs("/home/dev/agents-home/tasks/task-d"),
            worktree: None,
        },
    ];
    reviewer_task.teammate_entries = vec![
        abs("/home/dev/agents-home/tasks/task-b/split-proposal-1.json"),
        abs("/home/dev/agents-home/tasks/task-d/prompt.md"),
        // Listed by a caller by mistake: the private directories are refused, whatever the list says.
        abs("/home/dev/agents-home/tasks/task-b/tmp"),
        abs("/home/dev/agents-home/tasks/task-b/cache"),
        // Not a direct child of a teammate's task directory: refused.
        abs("/home/dev/agents-home/tasks/task-b/cache/serena"),
        abs("/home/dev/agents-home/tasks/task-c/prompt.md"),
    ];

    let rules = sandbox_rules(
        &reviewer_task,
        &base_agent(CliKind::Gemini, SandboxMode::Full),
        &base_env(),
    )
    .expect("reviewer rules");
    let read = rules.readable().expect("full readable");

    assert_all_present(
        read,
        &[
            "/home/dev/agents-home/tasks/task-b/split-proposal-1.json",
            "/home/dev/agents-home/tasks/task-d/prompt.md",
            "/home/dev/agents-home/worktrees/team-agents/task-b",
        ],
        "teammate readable",
    );
    assert_none_present(
        read,
        &[
            "/home/dev/agents-home/tasks/task-b",
            "/home/dev/agents-home/tasks/task-b/tmp",
            "/home/dev/agents-home/tasks/task-b/cache",
            "/home/dev/agents-home/tasks/task-b/cache/serena",
            "/home/dev/agents-home/tasks/task-c/prompt.md",
        ],
        "teammate readable",
    );
    for private in [
        "/home/dev/agents-home/tasks/task-b/tmp/x",
        "/home/dev/agents-home/tasks/task-b/cache/serena/serena_config.yml",
    ] {
        assert_eq!(
            grants_covering(read, private),
            Vec::<String>::new(),
            "a teammate's private file {private} is under no readable grant"
        );
    }
    assert_eq!(
        grants_covering(
            rules.writable(),
            "/home/dev/agents-home/tasks/task-b/split-proposal-1.json"
        ),
        Vec::<String>::new(),
        "nothing of a teammate's is writable"
    );
}

#[test]
fn forbidden_paths_are_never_returned_even_when_supplied_as_extras_or_env() {
    let forbidden_inputs: &[&str] = &[
        "/home/dev/agents-home",
        "/home/dev/agents-home/secrets.toml",
        "/home/dev/agents-home/state.json",
        "/home/dev/agents-home/history.db",
        "/home/dev/agents-home/worktrees",
        "/home/dev/agents-home/tasks/other-team-task",
        "/home/dev/agents-home/worktrees/other-repo/other-team-task",
        "/home/dev/.ssh",
        "/home/dev/.ssh/id_ed25519",
        "/home/dev/.gnupg",
        "/home/dev/.gnupg/secring.gpg",
        "/home/dev/.config/gh",
        "/home/dev/.config/gh/hosts.yml",
        "/home/dev/.config",
        "/home/dev",
        "/",
        "/home/dev/repos/team-agents",
        "/home/dev/repos/team-agents/src",
        "/home/dev/ok/../.ssh",
        "/home/dev/.config/opencode/..",
    ];

    let mut env = base_env();
    for p in forbidden_inputs {
        env.path_dirs.push(abs(p));
        env.resolved_binaries.push(abs(p));
    }

    let mut agent = base_agent(CliKind::Claude, SandboxMode::Full);
    agent.signing_key = None;
    agent.extra_writable = forbidden_inputs.iter().map(|p| spath(p)).collect();
    agent.extra_writable.push(spath("~"));
    agent.extra_writable.push(spath("~/.ssh"));
    agent.extra_writable.push(spath("~/.config"));
    agent.extra_writable.push(spath("/home/dev/repos/team-agents/.git"));
    agent
        .extra_writable
        .push(spath("/home/dev/repos/team-agents/.git/hooks"));
    agent
        .extra_writable
        .push(spath("/home/dev/repos/team-agents/.git/config"));
    agent
        .extra_writable
        .push(spath("/home/dev/repos/team-agents/.git/info"));
    agent.extra_readable = forbidden_inputs.iter().map(|p| spath(p)).collect();
    agent.extra_readable.push(spath("~"));
    agent.extra_readable.push(spath("~/.config/gh"));
    agent
        .account_env
        .insert(env_key("CLAUDE_CONFIG_DIR"), "/home/dev/.ssh".to_owned());

    let rules: SandboxRules = sandbox_rules(&base_task(), &agent, &env).expect("full rules");
    let readable = rules.readable().expect("full readable");

    let must_not_appear_anywhere: &[&str] = &[
        "/home/dev/agents-home",
        "/home/dev/agents-home/secrets.toml",
        "/home/dev/agents-home/state.json",
        "/home/dev/agents-home/history.db",
        "/home/dev/agents-home/worktrees",
        "/home/dev/agents-home/tasks/other-team-task",
        "/home/dev/agents-home/worktrees/other-repo/other-team-task",
        "/home/dev/.ssh",
        "/home/dev/.ssh/id_ed25519",
        "/home/dev/.gnupg",
        "/home/dev/.gnupg/secring.gpg",
        "/home/dev/.config/gh",
        "/home/dev/.config/gh/hosts.yml",
        "/home/dev/.config",
        "/home/dev",
        "/",
        "/home/dev/repos/team-agents",
        "/home/dev/repos/team-agents/src",
    ];

    assert_none_present(rules.writable(), must_not_appear_anywhere, "writable");
    assert_none_present(readable, must_not_appear_anywhere, "readable");
    assert_none_present(
        rules.writable(),
        &[
            "/home/dev/repos/team-agents/.git",
            "/home/dev/repos/team-agents/.git/hooks",
            "/home/dev/repos/team-agents/.git/config",
            "/home/dev/repos/team-agents/.git/info",
        ],
        "writable git internals",
    );
}

#[test]
fn allows_writable_refuses_git_common_dir_parent_and_internals_without_repo_checkout() {
    let mut task = base_task();
    task.repo_checkout = None;
    task.git_common_dir = Some(abs("/srv/repos/bare.git"));
    task.git_worktree_dir = Some(abs("/srv/repos/bare.git/worktrees/task-1"));

    let mut agent = base_agent(CliKind::Claude, SandboxMode::Writes);
    agent.extra_writable = vec![
        spath("/srv/repos/bare.git"),
        spath("/srv/repos"),
        spath("/srv/repos/bare.git/config"),
        spath("/srv/repos/bare.git/hooks"),
        spath("/srv/repos/bare.git/hooks/pre-commit"),
        spath("/srv/repos/bare.git/info"),
        spath("/srv/repos/bare.git/info/exclude"),
    ];

    let rules = sandbox_rules(&task, &agent, &base_env()).expect("writes rules");
    assert_all_present(
        rules.writable(),
        &[
            "/srv/repos/bare.git/objects",
            "/srv/repos/bare.git/refs/heads/agents/agent-a",
            "/srv/repos/bare.git/logs/refs/heads/agents/agent-a",
            "/srv/repos/bare.git/worktrees/task-1",
        ],
        "allowed git subdirs",
    );
    assert_none_present(
        rules.writable(),
        &[
            "/srv/repos/bare.git",
            "/srv/repos",
            "/srv/repos/bare.git/config",
            "/srv/repos/bare.git/hooks",
            "/srv/repos/bare.git/hooks/pre-commit",
            "/srv/repos/bare.git/info",
            "/srv/repos/bare.git/info/exclude",
        ],
        "forbidden git internals",
    );
}

#[test]
fn allows_teammate_refuses_worktrees_and_tasks_roots() {
    let mut task = base_task();
    task.teammate_places = vec![
        TeammatePlaces {
            task_dir: abs("/home/dev/agents-home/tasks"),
            worktree: Some(abs("/home/dev/agents-home/worktrees")),
        },
        TeammatePlaces {
            task_dir: abs("/home/dev/agents-home"),
            worktree: None,
        },
        TeammatePlaces {
            task_dir: abs("/home/dev/agents-home/tasks/task-mate"),
            worktree: Some(abs("/home/dev/agents-home/worktrees/team-agents/task-mate")),
        },
    ];

    task.teammate_entries = vec![abs("/home/dev/agents-home/tasks/task-mate/split-proposal-1.json")];

    let agent = base_agent(CliKind::Claude, SandboxMode::Full);
    let rules = sandbox_rules(&task, &agent, &base_env()).expect("full rules");
    let readable = rules.readable().expect("readable list");

    assert_all_present(
        readable,
        &[
            "/home/dev/agents-home/tasks/task-mate/split-proposal-1.json",
            "/home/dev/agents-home/worktrees/team-agents/task-mate",
        ],
        "specific teammate places",
    );
    assert_eq!(
        grants_covering(readable, "/home/dev/agents-home/tasks/task-mate/tmp"),
        Vec::<String>::new(),
        "no readable grant covers a teammate's tmp"
    );
    assert_eq!(
        grants_covering(readable, "/home/dev/agents-home/tasks/task-mate/cache"),
        Vec::<String>::new(),
        "no readable grant covers a teammate's cache"
    );
    assert_eq!(
        grants_covering(
            rules.writable(),
            "/home/dev/agents-home/tasks/task-mate/split-proposal-1.json"
        ),
        Vec::<String>::new(),
        "nothing of a teammate's is writable"
    );
    assert_none_present(
        readable,
        &[
            "/home/dev/agents-home/tasks",
            "/home/dev/agents-home/worktrees",
            "/home/dev/agents-home",
        ],
        "teammate roots",
    );
}

#[test]
fn connectable_socket_is_separate_from_readable_and_writable_places() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let socket = abs("/sockets/bus-task.sock");
        let rules = sandbox_rules(&base_task(), &base_agent(CliKind::Claude, mode), &base_env())
            .expect("enabled rules")
            .with_connectable(socket.clone())
            .with_connectable(socket);
        let json = serde_json::to_value(&rules).expect("serialize");
        assert_eq!(json["connectable"], serde_json::json!(["/sockets/bus-task.sock"]));
        assert_eq!(
            rules.scopes().contains(&SandboxScope::UnixPaths),
            mode == SandboxMode::Full
        );
        assert!(!contains_path(rules.writable(), "/sockets/bus-task.sock"));
        assert!(
            !rules
                .readable()
                .is_some_and(|paths| contains_path(paths, "/sockets/bus-task.sock"))
        );
    }
}

#[test]
fn connectable_accessor_returns_the_configured_socket_places() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let socket = abs("/sockets/bus.sock");
        let rules = sandbox_rules(&base_task(), &base_agent(CliKind::Claude, mode), &base_env())
            .unwrap()
            .with_connectable(socket.clone());
        assert_eq!(rules.connectable(), &[socket]);
    }
}

#[test]
fn sandbox_rules_exclude_packed_refs_dir_from_writable() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let rules = sandbox_rules(&base_task(), &base_agent(CliKind::Claude, mode), &base_env())
            .expect("sandboxed mode yields rules");
        assert!(
            !grants_access_to(
                rules.writable(),
                Path::new("/home/dev/repos/team-agents/.git/packed-refs.d/packed-refs")
            ),
            "mode {mode:?} must not grant <common>/packed-refs.d writable: a run could rewrite every packed ref; got: {:?}",
            rules.writable()
        );
        assert!(
            !contains_path(rules.writable(), "/home/dev/repos/team-agents/.git"),
            "mode {mode:?} must keep <common> top level read-only"
        );
    }
}

/// Whether some entry of `list` is `target` itself or one of its ancestors, so that it grants access to `target`.
fn grants_access_to(list: &[AbsolutePath], target: &Path) -> bool {
    list.iter().any(|entry| target.starts_with(entry.as_path()))
}

#[test]
fn full_mode_grants_no_access_to_the_run_token_files_of_agents_home() {
    // The daemon keeps the tokens of live runs in `AGENTS_HOME/run-tokens`: no run may read or write them.
    let run_tokens = Path::new("/home/dev/agents-home/run-tokens");
    let mate = TeammatePlaces {
        task_dir: abs("/home/dev/agents-home/tasks/task-b"),
        worktree: Some(abs("/home/dev/agents-home/worktrees/team-agents/task-b")),
    };
    let solo = base_task();
    let mut reviewer = base_task();
    reviewer.worktree = None;
    reviewer.git_common_dir = None;
    reviewer.git_worktree_dir = None;
    reviewer.teammate_places = vec![mate];
    for task in [solo, reviewer] {
        for cli in [CliKind::Claude, CliKind::Gemini] {
            let rules =
                sandbox_rules(&task, &base_agent(cli, SandboxMode::Full), &base_env()).expect("full mode yields rules");
            let readable = rules.readable().expect("full mode has readable list");
            assert!(
                !grants_access_to(readable, run_tokens),
                "a full-mode run must not read the run-token files: {readable:?}"
            );
            assert!(
                !grants_access_to(rules.writable(), run_tokens),
                "a full-mode run must not write the run-token files: {:?}",
                rules.writable()
            );
        }
    }
}

#[test]
fn records_are_never_granted_through_extras_or_teammate_places() {
    let records = "/home/dev/agents-home/records";
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let mut task = base_task();
        task.teammate_places.push(TeammatePlaces {
            task_dir: abs(records),
            worktree: Some(abs(&format!("{records}/task-b"))),
        });
        let mut agent = base_agent(CliKind::Codex, mode);
        agent.extra_writable.push(spath(records));
        agent.extra_readable.push(spath(records));
        let rules = sandbox_rules(&task, &agent, &base_env()).unwrap();
        for path in rules.writable().iter().chain(rules.readable().into_iter().flatten()) {
            assert!(!Path::new(records).starts_with(path.as_path()), "{path:?}");
            assert!(!path.as_path().starts_with(records), "{path:?}");
        }
    }
}

#[test]
fn a_full_sandbox_cannot_read_supervisor_tokens() {
    let protected = [
        "/home/dev/agents-home/supervisors",
        "/home/dev/agents-home/supervisors/alpha",
        "/home/dev/agents-home/supervisors/alpha/token",
        "/home/dev/agents-home/supervisor-socket",
        "/home/dev/agents-home/supervisor-socket/supervisor.sock",
    ];
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let mut task = base_task();
        for path in protected {
            task.teammate_places.push(TeammatePlaces {
                task_dir: abs(path),
                worktree: Some(abs(&format!("{path}/teammate"))),
            });
            task.teammate_entries.push(abs(path));
        }
        let mut agent = base_agent(CliKind::Claude, mode);
        agent.extra_writable.extend(protected.iter().map(|path| spath(path)));
        agent.extra_readable.extend(protected.iter().map(|path| spath(path)));
        let mut env = base_env();
        env.path_dirs.extend(protected.iter().map(|path| abs(path)));
        env.resolved_binaries.extend(protected.iter().map(|path| abs(path)));
        let rules = sandbox_rules(&task, &agent, &env).unwrap();
        for grant in rules.writable().iter().chain(rules.readable().into_iter().flatten()) {
            for path in protected {
                assert!(
                    !Path::new(path).starts_with(grant.as_path()),
                    "no sandbox grant may cover the supervisor path {path}: {grant:?}"
                );
                assert!(
                    !grant.as_path().starts_with(path),
                    "the supervisor path {path} must not be granted: {grant:?}"
                );
            }
        }
    }
}

#[test]
fn writes_grant_only_the_agents_own_branch_directories() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Writes),
        &base_env(),
    )
    .expect("writes mode yields rules");
    let writable = rules.writable();
    for own in [
        "/home/dev/repos/team-agents/.git/refs/heads/agents/agent-a/task-a",
        "/home/dev/repos/team-agents/.git/logs/refs/heads/agents/agent-a/task-a",
    ] {
        assert!(
            grants_access_to(writable, Path::new(own)),
            "{own} must be writable; got: {writable:?}"
        );
    }
    for foreign in [
        "/home/dev/repos/team-agents/.git/refs/heads/agents/agent-b/task-b",
        "/home/dev/repos/team-agents/.git/refs/heads/main",
        "/home/dev/repos/team-agents/.git/refs/remotes/origin/main",
        "/home/dev/repos/team-agents/.git/refs/team-agents/published/agents/agent-a/task-a",
        "/home/dev/repos/team-agents/.git/refs/team-agents/reviewed/agents/agent-a/task-a",
        "/home/dev/repos/team-agents/.git/logs/refs/remotes/origin/main",
        "/home/dev/repos/team-agents/.git/packed-refs.d/packed-refs",
    ] {
        assert!(
            !grants_access_to(writable, Path::new(foreign)),
            "{foreign} must not be writable"
        );
    }
}

#[test]
fn private_cache_places_follow_mode_and_shared_toolchains_stay_readable() {
    for mode in [SandboxMode::Writes, SandboxMode::Full, SandboxMode::Off] {
        let rules = sandbox_rules(&base_task(), &base_agent(CliKind::Claude, mode), &base_env());
        if mode == SandboxMode::Off {
            assert_eq!(rules, None);
            continue;
        }
        let rules = rules.expect("sandbox rules");
        for shared in [".cargo", ".rustup", "go", ".cache"] {
            let path = Path::new("/home/dev").join(shared);
            assert!(!rules.writable().iter().any(|grant| path.starts_with(grant.as_path())));
        }
        for cache in ["cargo", "go", "go/pkg/mod", "go-build", "xdg"] {
            let path = Path::new("/home/dev/agents-home/tasks/task-a/cache").join(cache);
            assert!(rules.writable().iter().any(|grant| path.starts_with(grant.as_path())));
        }
        if mode == SandboxMode::Full {
            let readable = rules.readable().expect("full restricts reads");
            for tool in [".cargo/bin/cargo", ".rustup/toolchains/1.99.1/bin/rustc"] {
                let path = Path::new("/home/dev").join(tool);
                assert!(
                    readable.iter().any(|grant| path.starts_with(grant.as_path())),
                    "{path:?}"
                );
            }
        }
    }
}

#[test]
fn an_agent_without_a_name_gets_no_ref_directory() {
    let mut task = base_task();
    task.agent = None;
    let rules = sandbox_rules(&task, &base_agent(CliKind::Claude, SandboxMode::Writes), &base_env())
        .expect("writes mode yields rules");
    for path in [
        "/home/dev/repos/team-agents/.git/refs/heads/agents/agent-a/task-a",
        "/home/dev/repos/team-agents/.git/logs/refs/heads/agents/agent-a/task-a",
    ] {
        assert!(
            !grants_access_to(rules.writable(), Path::new(path)),
            "{path} must not be writable without a name"
        );
    }
}

#[test]
fn extra_writable_and_cli_overrides_cannot_regrant_shared_build_caches() {
    for shared in [".cargo", ".rustup", "go", ".cache"] {
        let mut agent = base_agent(CliKind::Claude, SandboxMode::Full);
        let path = format!("/home/dev/{shared}");
        agent.extra_writable.push(spath(&path));
        agent
            .account_env
            .insert(env_key("CLAUDE_CONFIG_DIR"), format!("{path}/cli"));
        let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("rules");
        assert!(
            !rules
                .writable()
                .iter()
                .any(|grant| { grant.as_path().starts_with(&path) || Path::new(&path).starts_with(grant.as_path()) }),
            "{shared}: {:?}",
            rules.writable()
        );
    }
}

#[test]
fn missing_cli_variable_names_the_first_variable_a_cli_needs() {
    type Case<'a> = (CliKind, &'a [(&'a str, &'a str)], Option<&'a str>);
    let cases: &[Case<'_>] = &[
        (CliKind::Claude, &[], Some("CLAUDE_CONFIG_DIR")),
        (
            CliKind::Claude,
            &[("CLAUDE_CONFIG_DIR", "/home/dev/.claude-comp")],
            None,
        ),
        (
            CliKind::Claude,
            &[("CLAUDE_CONFIG_DIR", "relative/dir")],
            Some("CLAUDE_CONFIG_DIR"),
        ),
        (CliKind::Codex, &[], Some("CODEX_HOME")),
        (CliKind::Codex, &[("CODEX_HOME", "/home/dev/.codex-second")], None),
        (CliKind::Gemini, &[], None),
        (CliKind::Gemini, &[("GEMINI_CLI_HOME", "/home/dev/.gemini-alt")], None),
        (CliKind::Opencode, &[], Some("XDG_CONFIG_HOME")),
        (
            CliKind::Opencode,
            &[("XDG_CONFIG_HOME", "/home/dev/.alt-cfg")],
            Some("XDG_DATA_HOME"),
        ),
        (
            CliKind::Opencode,
            &[
                ("XDG_CONFIG_HOME", "/home/dev/.alt-cfg"),
                ("XDG_DATA_HOME", "/home/dev/.alt-data"),
            ],
            Some("XDG_STATE_HOME"),
        ),
        (
            CliKind::Opencode,
            &[
                ("XDG_CONFIG_HOME", "/home/dev/.alt-cfg"),
                ("XDG_DATA_HOME", "/home/dev/.alt-data"),
                ("XDG_STATE_HOME", "/home/dev/.alt-state"),
            ],
            None,
        ),
    ];

    for (cli, env_pairs, expected) in cases {
        let account_env: BTreeMap<EnvName, String> =
            env_pairs.iter().map(|(k, v)| (env_key(k), (*v).to_owned())).collect();
        assert_eq!(
            crate::sandbox::missing_cli_variable(*cli, &account_env),
            *expected,
            "{cli:?} with {env_pairs:?}"
        );
    }
}

#[test]
fn full_mode_reads_the_opencode_binary_directory_only_for_opencode() {
    let mut opencode = base_agent(CliKind::Opencode, SandboxMode::Full);
    opencode.account_env = [
        ("XDG_CONFIG_HOME", "/home/dev/.alt-cfg"),
        ("XDG_DATA_HOME", "/home/dev/.alt-data"),
        ("XDG_STATE_HOME", "/home/dev/.alt-state"),
    ]
    .iter()
    .map(|(k, v)| (env_key(k), (*v).to_owned()))
    .collect();
    let rules = sandbox_rules(&base_task(), &opencode, &base_env()).expect("full rules");
    assert_all_present(
        rules.readable().expect("full readable"),
        &["/home/dev/.opencode"],
        "opencode readable",
    );
    assert_none_present(rules.writable(), &["/home/dev/.opencode"], "opencode writable");

    let claude = base_agent(CliKind::Claude, SandboxMode::Full);
    let rules = sandbox_rules(&base_task(), &claude, &base_env()).expect("full rules");
    assert_none_present(
        rules.readable().expect("full readable"),
        &["/home/dev/.opencode"],
        "claude readable",
    );
}

#[test]
fn a_variable_or_extra_path_naming_a_protected_cli_directory_is_never_granted() {
    type Case<'a> = (CliKind, &'a [(&'a str, &'a str)], &'a [&'a str], &'a str);
    // Each case grants a protected directory in one way: as the variable itself, below it, above it, or by an extra path.
    let cases: &[Case<'_>] = &[
        (
            CliKind::Claude,
            &[("CLAUDE_CONFIG_DIR", "/home/dev/.claude")],
            &[],
            "/home/dev/.claude",
        ),
        (
            CliKind::Claude,
            &[("CLAUDE_CONFIG_DIR", "/home/dev/.claude/sub")],
            &[],
            "/home/dev/.claude/sub",
        ),
        (CliKind::Claude, &[("CLAUDE_CONFIG_DIR", "/home/dev")], &[], "/home/dev"),
        (
            CliKind::Claude,
            &[("CLAUDE_CONFIG_DIR", "/home/dev/.claude-comp")],
            &["~/.claude"],
            "/home/dev/.claude",
        ),
        (
            CliKind::Codex,
            &[("CODEX_HOME", "/home/dev/.codex")],
            &[],
            "/home/dev/.codex",
        ),
        (
            CliKind::Opencode,
            &[("OPENCODE_CONFIG_DIR", "/home/dev/.opencode")],
            &[],
            "/home/dev/.opencode",
        ),
        (
            CliKind::Opencode,
            &[("XDG_DATA_HOME", "/home/dev/.local/share")],
            &[],
            "/home/dev/.local/share/opencode",
        ),
        (
            CliKind::Opencode,
            &[("XDG_STATE_HOME", "/home/dev/.local/state")],
            &[],
            "/home/dev/.local/state/opencode",
        ),
        (
            CliKind::Opencode,
            &[("XDG_CONFIG_HOME", "/home/dev/.config")],
            &["~/.opencode"],
            "/home/dev/.config/opencode",
        ),
    ];
    for (cli, env_pairs, extra, forbidden) in cases {
        let mut agent = base_agent(*cli, SandboxMode::Writes);
        agent.account_env = env_pairs.iter().map(|(k, v)| (env_key(k), (*v).to_owned())).collect();
        agent.extra_writable = extra.iter().map(|p| spath(p)).collect();
        let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("writes rules");
        assert_none_present(
            rules.writable(),
            &[forbidden],
            &format!("{cli:?} {env_pairs:?} {extra:?}"),
        );
    }
}

#[test]
fn a_missing_cli_variable_names_its_own_default_directory() {
    type Case<'a> = (CliKind, &'a [(&'a str, &'a str)], Option<(&'a str, &'a str)>);
    let cases: &[Case<'_>] = &[
        (CliKind::Claude, &[], Some(("CLAUDE_CONFIG_DIR", "/home/dev/.claude"))),
        (CliKind::Codex, &[], Some(("CODEX_HOME", "/home/dev/.codex"))),
        (CliKind::Gemini, &[], None),
        (
            CliKind::Opencode,
            &[],
            Some(("XDG_CONFIG_HOME", "/home/dev/.config/opencode")),
        ),
        (
            CliKind::Opencode,
            &[("XDG_CONFIG_HOME", "/home/dev/.alt-cfg")],
            Some(("XDG_DATA_HOME", "/home/dev/.local/share/opencode")),
        ),
        (
            CliKind::Opencode,
            &[
                ("XDG_CONFIG_HOME", "/home/dev/.alt-cfg"),
                ("XDG_DATA_HOME", "/home/dev/.alt-data"),
            ],
            Some(("XDG_STATE_HOME", "/home/dev/.local/state/opencode")),
        ),
        (
            CliKind::Opencode,
            &[
                ("XDG_CONFIG_HOME", "/home/dev/.alt-cfg"),
                ("XDG_DATA_HOME", "/home/dev/.alt-data"),
                ("XDG_STATE_HOME", "/home/dev/.alt-state"),
            ],
            None,
        ),
    ];
    for (cli, env_pairs, expected) in cases {
        let account_env: BTreeMap<EnvName, String> =
            env_pairs.iter().map(|(k, v)| (env_key(k), (*v).to_owned())).collect();
        let found = crate::sandbox::missing_cli_state(*cli, &account_env, Path::new("/home/dev"))
            .map(|(name, dir)| (name, dir.display().to_string()));
        let expected = expected.map(|(name, dir)| (name, dir.to_owned()));
        assert_eq!(found, expected, "{cli:?} with {env_pairs:?}");
    }
}

// Characterisation (TDD-4): the common safety filter already refused these grants; this test pins it for every CLI, so
// that an `extra_writable` entry naming a protected directory cannot be granted by a later change of the filter.
#[test]
fn an_extra_writable_naming_a_protected_cli_directory_is_never_granted() {
    let protected = [
        "/home/dev/.claude",
        "/home/dev/.claude.json",
        "/home/dev/.codex",
        "/home/dev/.gemini",
        "/home/dev/.config/opencode",
        "/home/dev/.local/share/opencode",
        "/home/dev/.local/state/opencode",
        "/home/dev/.opencode",
    ];
    let clis = [CliKind::Claude, CliKind::Codex, CliKind::Gemini, CliKind::Opencode];
    for cli in clis {
        for dir in protected {
            let mut agent = base_agent(cli, SandboxMode::Writes);
            agent.extra_writable = vec![spath(dir), spath(&format!("{dir}/sub"))];
            let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("writes rules");
            // #875: a gemini run is granted its own fixed `~/.gemini` whatever its extra paths say.
            if !(cli == CliKind::Gemini && dir == "/home/dev/.gemini") {
                assert_none_present(rules.writable(), &[dir], &format!("{cli:?} extra {dir}"));
            }
            assert_none_present(
                rules.writable(),
                &[&format!("{dir}/sub")],
                &format!("{cli:?} extra {dir}/sub"),
            );
        }
    }
}

// Rule (#860): a place the harness computes itself (the ref namespace of a swapped task's branch owner, inside the git
// common directory of a checkout) is granted as it is, once, and not through the filter of user-supplied paths.
#[test]
fn a_trusted_writable_place_is_added_once() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let place = abs("/home/dev/repos/team-agents/.git/refs/heads/agents/second-codex");
        let rules = sandbox_rules(&base_task(), &base_agent(CliKind::Claude, mode), &base_env())
            .expect("sandboxed mode yields rules")
            .with_trusted_writable(place.clone())
            .with_trusted_writable(place.clone());
        let granted = rules.writable().iter().filter(|path| **path == place).count();
        assert_eq!(
            granted,
            1,
            "mode {mode:?}: the place is writable once; got: {:?}",
            rules.writable()
        );
    }
}

// A run's temporary files live in its task, and no mode grants `/tmp` or `~/.serena`: another agent's files there
// would be readable and writable by this run.
#[test]
fn temporary_files_and_serena_data_are_not_granted_outside_the_task() {
    let mut env = base_env();
    env.temp_dir = abs("/home/dev/agents-home/tasks/task-a/tmp");
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let rules = sandbox_rules(&base_task(), &base_agent(CliKind::Claude, mode), &env).expect("sandboxed");
        for outside in ["/tmp/shared-x", "/tmp/.make.command.lck", "/home/dev/.serena/x"] {
            let path = Path::new(outside);
            assert!(
                !rules.writable().iter().any(|grant| path.starts_with(grant.as_path())),
                "{outside} must not be writable in {mode:?}"
            );
        }
        let own = Path::new("/home/dev/agents-home/tasks/task-a/tmp/x");
        assert!(
            rules.writable().iter().any(|grant| own.starts_with(grant.as_path())),
            "the task's temporary directory must be writable in {mode:?}"
        );
    }
    assert!(sandbox_rules(&base_task(), &base_agent(CliKind::Claude, SandboxMode::Off), &env).is_none());
}

// Item 7.1, R1: every CLI's run gets its task's private socket directory, which is also its TMPDIR, granted writable
// to that run only.
#[test]
fn cli_socket_directory_is_granted_to_every_cli() {
    let task = base_task();
    let socket_dir = cli_socket_root().join("task-a");
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for cli in [CliKind::Claude, CliKind::Opencode, CliKind::Codex, CliKind::Gemini] {
            let rules = sandbox_rules(&task, &base_agent(cli, mode), &base_env()).expect("sandboxed");
            let has_grant = rules
                .writable()
                .iter()
                .any(|grant| grant.as_path() == socket_dir.as_path());
            assert!(has_grant, "socket directory of {cli:?} in {mode:?}");
        }
    }
}

// #875: agy (the `gemini` CLI) keeps its state in `~/.gemini` and no variable moves it, so a gemini run is granted that
// directory whatever its account sets, and needs no variable at all.
#[test]
fn a_gemini_run_writes_its_fixed_home_whatever_its_account_names() {
    let envs: [&[(&str, &str)]; 2] = [&[], &[("GEMINI_CLI_HOME", "/home/dev/cli-state/gemini")]];
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for env_pairs in envs {
            let mut agent = base_agent(CliKind::Gemini, mode);
            agent.account_env = env_pairs.iter().map(|(k, v)| (env_key(k), (*v).to_owned())).collect();
            let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("sandboxed mode yields rules");
            let label = format!("{mode:?} {env_pairs:?}");
            assert_all_present(rules.writable(), &["/home/dev/.gemini"], &label);
            assert_none_present(
                rules.writable(),
                &["/home/dev/cli-state/gemini", "/home/dev/.claude", "/home/dev/.codex"],
                &label,
            );
        }
    }
}

// #875: the fixed home of one CLI is never granted to the runs of another, not even when their account names it.
#[test]
fn only_a_gemini_run_gets_the_gemini_home() {
    let cases: &[(CliKind, &[(&str, &str)])] = &[
        (
            CliKind::Claude,
            &[
                ("CLAUDE_CONFIG_DIR", "/home/dev/cli-state/claude"),
                ("GEMINI_CLI_HOME", "/home/dev/.gemini"),
            ],
        ),
        (
            CliKind::Codex,
            &[
                ("CODEX_HOME", "/home/dev/cli-state/codex"),
                ("GEMINI_CLI_HOME", "/home/dev/.gemini"),
            ],
        ),
        (
            CliKind::Opencode,
            &[
                ("XDG_CONFIG_HOME", "/home/dev/cli-state/opencode/config"),
                ("XDG_DATA_HOME", "/home/dev/cli-state/opencode/data"),
                ("XDG_STATE_HOME", "/home/dev/cli-state/opencode/state"),
                ("GEMINI_CLI_HOME", "/home/dev/.gemini"),
            ],
        ),
    ];
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for (cli, env_pairs) in cases {
            let mut agent = base_agent(*cli, mode);
            agent.account_env = env_pairs.iter().map(|(k, v)| (env_key(k), (*v).to_owned())).collect();
            let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("sandboxed mode yields rules");
            assert_none_present(
                rules.writable(),
                &["/home/dev/.gemini", "/home/dev/.gemini/antigravity-cli"],
                &format!("{mode:?} {cli:?}"),
            );
        }
    }
}

// The socket directory is a short name derived from the task, so opencode's socket path fits its length limit.
#[test]
fn cli_socket_directory_is_named_after_the_task_and_fits_opencode_socket_paths() {
    let task_dir = abs("/home/dev/agents-home/tasks/task-20261214-134938-6bcx");
    let dir = cli_socket_dir(&task_dir).expect("a task directory has a name");
    assert_eq!(dir, cli_socket_root().join("task-20261214-134938-6bcx"));
    // opencode binds `<dir>/opencode-pty-<uid>/<32 hex digits>.sock`, which must fit a 108-byte `sun_path`.
    // Measured under the daemon's production temporary directory, `/tmp`, so the bound does not depend on the host
    // that runs the test (the gate's `TMPDIR` is longer).
    let production_dir = cli_socket_root_in(Path::new("/tmp")).join("task-20261214-134938-6bcx");
    let longest_socket = production_dir.as_os_str().len() + "/opencode-pty-1000000/".len() + 32 + ".sock".len();
    assert!(
        longest_socket < 108,
        "socket path of {longest_socket} bytes is too long"
    );
    assert_eq!(cli_socket_dir(&abs("/")), None);
}

// Item 7.1, K1: a run is granted its own socket directory, never the directory that holds the socket directories of
// all tasks, and never another task's directory.
#[test]
fn a_run_is_granted_its_own_socket_directory_and_not_the_root_of_all() {
    let task = base_task();
    let root = cli_socket_root();
    let own = cli_socket_dir(&task.task_dir).expect("a task directory has a name");
    assert!(own.starts_with(&root), "the own directory {own:?} lies under the root");
    let other = root.join("task-other");
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let rules = sandbox_rules(&task, &base_agent(CliKind::Claude, mode), &base_env()).expect("sandboxed");
        let writable = rules.writable();
        assert!(
            !writable.iter().any(|grant| grant.as_path() == root.as_path()),
            "root in {mode:?}"
        );
        assert!(
            !writable.iter().any(|grant| grant.as_path() == other.as_path()),
            "another task in {mode:?}"
        );
        assert!(
            writable.iter().any(|grant| grant.as_path() == own.as_path()),
            "own directory in {mode:?}"
        );
    }
}

#[test]
fn cli_socket_root_is_a_tam_directory_under_the_given_temporary_directory() {
    assert_eq!(
        cli_socket_root_in(Path::new("/var/tmp/scratch")),
        Path::new("/var/tmp/scratch/tam")
    );
}

#[test]
fn teammate_entries_are_listed_apart_from_the_readable_places() {
    let mut reviewer_task = base_task();
    reviewer_task.worktree = None;
    reviewer_task.git_common_dir = None;
    reviewer_task.git_worktree_dir = None;
    reviewer_task.teammate_places = vec![TeammatePlaces {
        task_dir: abs("/home/dev/agents-home/tasks/task-b"),
        worktree: None,
    }];
    reviewer_task.teammate_entries = vec![
        abs("/home/dev/agents-home/tasks/task-b/split-proposal-1.json"),
        // Private: never listed, so it is never opened for a teammate grant.
        abs("/home/dev/agents-home/tasks/task-b/tmp"),
    ];

    let rules = sandbox_rules(
        &reviewer_task,
        &base_agent(CliKind::Gemini, SandboxMode::Full),
        &base_env(),
    )
    .expect("reviewer rules");

    assert_eq!(
        rules.teammate_readable(),
        [abs("/home/dev/agents-home/tasks/task-b/split-proposal-1.json")].as_slice()
    );
}

// #875: a sandboxed gemini run is not refused for a missing variable, and the variable it used to need grants nothing.
#[test]
fn a_gemini_account_needs_no_cli_variable() {
    let empty = BTreeMap::new();
    assert_eq!(crate::sandbox::missing_cli_variable(CliKind::Gemini, &empty), None);
    assert_eq!(
        crate::sandbox::missing_cli_state(CliKind::Gemini, &empty, Path::new("/home/dev")),
        None
    );
    let named = BTreeMap::from([(env_key("GEMINI_CLI_HOME"), "/home/dev/cli-state/gemini".to_owned())]);
    assert_eq!(crate::sandbox::cli_granted_paths(CliKind::Gemini, &named), Vec::new());
}

// Item 2.3 (S1): the repository rules files are never writable, even when `[sandbox] extra_writable` names them, and
// `full` mode reads only the copies under `run-config/rules/`, not the originals under `rules/`.
#[test]
fn rules_directories_are_never_writable_even_when_named_by_extra_writable() {
    let rules_places = [
        "/home/dev/agents-home/rules",
        "/home/dev/agents-home/rules/a.toml",
        "/home/dev/agents-home/run-config/rules",
        "/home/dev/agents-home/run-config/rules/a.toml",
    ];
    let extras = [
        "/home/dev/agents-home/rules",
        "/home/dev/agents-home/rules/a.toml",
        "/home/dev/agents-home/run-config/rules",
        "/home/dev/agents-home/run-config/rules/a.toml",
        "~/agents-home/rules",
        "~/agents-home/run-config/rules",
    ];
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let mut agent = base_agent(CliKind::Claude, mode);
        agent.extra_writable = extras.iter().map(|path| spath(path)).collect();
        agent.extra_readable = extras.iter().map(|path| spath(path)).collect();
        let rules = sandbox_rules(&base_task(), &agent, &base_env()).expect("non-off mode yields rules");

        for grant in rules.writable() {
            for forbidden in rules_places {
                assert!(
                    !Path::new(forbidden).starts_with(grant.as_path()),
                    "{mode:?} writable grant {grant:?} covers rules path {forbidden}"
                );
            }
        }
        if mode == SandboxMode::Full {
            let readable = rules.readable().expect("full mode has readable list");
            assert_all_present(readable, &["/home/dev/agents-home/run-config"], "full readable");
            for grant in readable {
                for forbidden in ["/home/dev/agents-home/rules", "/home/dev/agents-home/rules/a.toml"] {
                    assert!(
                        !Path::new(forbidden).starts_with(grant.as_path()),
                        "full readable grant {grant:?} covers rules path {forbidden}"
                    );
                }
            }
        }
    }
}

// #875: the fixed state of a CLI is `~/.gemini` for gemini and nothing for the CLIs whose state a variable moves.
#[test]
fn only_gemini_has_a_fixed_cli_state() {
    let home = Path::new("/home/dev");
    assert_eq!(
        crate::sandbox::cli_fixed_state(CliKind::Gemini, home),
        vec![home.join(".gemini")]
    );
    for cli in [CliKind::Claude, CliKind::Codex, CliKind::Opencode] {
        assert_eq!(
            crate::sandbox::cli_fixed_state(cli, home),
            Vec::<std::path::PathBuf>::new(),
            "{cli:?}"
        );
    }
}

#[test]
fn executable_lists_select_version_2_without_changing_normal_rules() {
    let normal = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Claude, SandboxMode::Full),
        &base_env(),
    )
    .unwrap();
    let before = serde_json::to_value(&normal).unwrap();
    assert_eq!(before["version"], 1);
    assert_eq!(before.get("executable"), None);
    for programs in [vec![], vec![abs("/bin/sh"), abs("/usr/bin/zażółć")]] {
        let rules = normal.clone().with_executable(programs.clone());
        let mut actual = serde_json::to_value(&rules).unwrap();
        assert_eq!(actual["version"], 2);
        assert_eq!(actual["executable"], serde_json::to_value(programs).unwrap());
        actual.as_object_mut().unwrap().remove("executable");
        actual["version"] = serde_json::json!(1);
        assert_eq!(actual, before);
    }
}

#[test]
fn writable_no_remove_serializes_separately_and_selects_version_2() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Codex, SandboxMode::Full),
        &base_env(),
    )
    .expect("sandbox enabled");
    let ordinary = rules.writable().to_vec();
    let places = vec![abs("/task/zażółć")];
    let rules = rules.with_writable_no_remove(places.clone());
    assert_eq!(rules.writable_no_remove(), places);
    assert_eq!(rules.writable(), ordinary);
    let value = serde_json::to_value(&rules).expect("serialize rules");
    assert_eq!(value["version"], 2);
    assert_eq!(value["writable_no_remove"], serde_json::json!(["/task/zażółć"]));
}

#[test]
fn empty_writable_no_remove_preserves_legacy_bytes() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let rules =
            sandbox_rules(&base_task(), &base_agent(CliKind::Codex, mode), &base_env()).expect("sandbox enabled");
        let before = serde_json::to_vec(&rules).expect("serialize legacy");
        let value = serde_json::to_value(&rules).expect("legacy fields");
        assert_eq!(value.get("writable_no_remove"), None);
        assert_eq!(rules.writable_no_remove(), []);
        assert_eq!(
            serde_json::to_vec(&rules.with_writable_no_remove(vec![])).expect("serialize empty"),
            before
        );
    }
}

#[test]
fn supervisor_rules_refuse_grants_overlapping_agents_home_and_secrets() {
    let agents_home = Path::new("/home/dev/agents-rs");
    let readable = vec![
        abs("/usr/local/share/team-agents/prompts"),
        abs("/home/dev/projects/x"),
        abs("/home/dev/agents-rs/tasks"),
        abs("/home/dev/agents-rs/supervisors/alpha"),
        abs("/home/dev/agents-rs/supervision/documents"),
        abs("/home/dev/agents-rs/prompts"),
        abs("/home/dev/agents-rs/secrets.toml"),
        abs("/home/dev/agents-rs/supervisors/beta"),
        abs("/home/dev"),
        abs("/home/dev/.ssh"),
        abs("/run/secrets"),
    ];
    let writable = vec![
        abs("/home/dev/state/work"),
        abs("/home/dev/agents-rs/work"),
        abs("/home/dev/agents-rs/tasks"),
        abs("/home/dev/.ssh"),
        abs("/run/secrets"),
    ];
    let name: SupervisorName = "alpha".parse().expect("valid supervisor name");
    let rules = supervisor_rules(&writable, &readable, &[], Path::new("/home/dev"), agents_home, &name);
    let reads = rules.readable().expect("full rules");
    for allowed in [
        "/usr/local/share/team-agents/prompts",
        "/home/dev/projects/x",
        "/home/dev/agents-rs/tasks",
        "/home/dev/agents-rs/supervisors/alpha",
        "/home/dev/agents-rs/supervision/documents",
    ] {
        assert!(contains_path(reads, allowed), "{allowed} must be readable: {reads:?}");
    }
    for denied in [
        "/home/dev/agents-rs/prompts",
        "/home/dev/agents-rs/secrets.toml",
        "/home/dev/agents-rs/supervisors/beta",
        "/home/dev",
        "/home/dev/.ssh",
        "/run/secrets",
    ] {
        assert!(
            !contains_path(reads, denied),
            "{denied} must not be readable: {reads:?}"
        );
    }
    assert!(
        !reads.iter().any(|p| agents_home.starts_with(p.as_path())),
        "no readable grant may be AGENTS_HOME or its ancestor: {reads:?}"
    );
    let writes = rules.writable();
    assert!(contains_path(writes, "/home/dev/state/work"));
    for denied in [
        "/home/dev/agents-rs/work",
        "/home/dev/agents-rs/tasks",
        "/home/dev/.ssh",
        "/run/secrets",
    ] {
        assert!(
            !contains_path(writes, denied),
            "{denied} must not be writable: {writes:?}"
        );
    }
}

#[test]
fn supervisor_rules_check_home_secret_dirs_when_agents_home_is_outside_home() {
    let home = Path::new("/home/dev");
    let agents_home = Path::new("/var/lib/team-agents");
    let readable = vec![
        abs("/home/dev/projects/x"),
        abs("/var/lib/team-agents/tasks"),
        abs("/home/dev/.ssh"),
        abs("/home/dev/.gnupg"),
        abs("/home/dev/.config"),
        abs("/home/dev/.config/gh"),
    ];
    let name: SupervisorName = "alpha".parse().expect("valid supervisor name");
    let rules = supervisor_rules(&[], &readable, &[], home, agents_home, &name);
    let reads = rules.readable().expect("full rules");
    for allowed in ["/home/dev/projects/x", "/var/lib/team-agents/tasks"] {
        assert!(contains_path(reads, allowed), "{allowed} must be readable: {reads:?}");
    }
    for denied in [
        "/home/dev/.ssh",
        "/home/dev/.gnupg",
        "/home/dev/.config",
        "/home/dev/.config/gh",
    ] {
        assert!(
            !contains_path(reads, denied),
            "{denied} must not be readable: {reads:?}"
        );
    }
}

#[test]
fn without_place_removes_a_writable_no_remove_entry() {
    let rules = sandbox_rules(
        &base_task(),
        &base_agent(CliKind::Codex, SandboxMode::Full),
        &base_env(),
    )
    .expect("sandbox enabled")
    .with_writable_no_remove(vec![abs("/task/one"), abs("/task/two")])
    .without_place(Path::new("/task/one"));
    assert_eq!(rules.writable_no_remove(), [abs("/task/two")]);
}

#[test]
fn a_team_run_cannot_write_the_supervision_documents() {
    let supervision = "/home/dev/agents-home/supervision";
    let documents = "/home/dev/agents-home/supervision/documents";
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let mut task = base_task();
        task.teammate_places.push(TeammatePlaces {
            task_dir: abs(documents),
            worktree: Some(abs(&format!("{documents}/task-b"))),
        });
        task.teammate_entries.push(abs(documents));
        let mut agent = base_agent(CliKind::Claude, mode);
        agent.extra_writable.push(spath(supervision));
        agent.extra_writable.push(spath(documents));
        agent.extra_readable.push(spath(supervision));
        agent.extra_readable.push(spath(documents));
        let rules = sandbox_rules(&task, &agent, &base_env()).expect("sandbox rules");
        for grant in rules.writable().iter().chain(rules.readable().into_iter().flatten()) {
            assert!(
                !Path::new(supervision).starts_with(grant.as_path()) && !grant.as_path().starts_with(supervision),
                "no team run grant may cover {supervision}: {grant:?}"
            );
        }
    }
}
