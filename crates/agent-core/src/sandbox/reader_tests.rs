//! Reader grants are independent of ordinary writable and program-directory grants.

use super::super::*;

fn abs(path: &str) -> AbsolutePath {
    path.parse().expect("absolute fixture path")
}

#[test]
fn reader_rules_keep_worktree_and_git_read_only_and_task_without_removal() {
    let task = TaskPlaces {
        worktree: Some(abs("/workspace")),
        task_dir: abs("/tasks/reader"),
        git_common_dir: Some(abs("/repo/.git")),
        git_worktree_dir: Some(abs("/repo/.git/worktrees/reader")),
        repo_checkout: Some(abs("/repo")),
        agent: None,
        bus_dir: abs("/bus"),
        teammate_places: Vec::new(),
        teammate_entries: Vec::new(),
    };
    let env = RunEnvironment {
        home: abs("/home/user"),
        agents_home: abs("/agents"),
        temp_dir: abs("/tasks/reader/tmp"),
        path_dirs: vec![abs("/usr/bin")],
        resolved_binaries: Vec::new(),
    };
    let agent = AgentSandboxConfig {
        cli: CliKind::Codex,
        mode: SandboxMode::Full,
        extra_writable: vec!["/unexpected-write".parse().unwrap()],
        extra_readable: vec!["/usr".parse().unwrap()],
        account_env: BTreeMap::from([("CODEX_HOME".parse().unwrap(), "/state/codex".to_owned())]),
        signing_key: None,
    };
    let programs = vec![abs("/usr/bin/cat"), abs("/lib/loader")];
    let libraries = vec![abs("/lib/libraries")];
    let rules = reader_rules_for_places(
        &task,
        &agent,
        &env,
        ReaderPlaces {
            programs: programs.clone(),
            readable: libraries,
        },
    );
    assert_eq!(rules.writable(), &[abs("/state/codex")]);
    assert_eq!(
        rules.writable_no_remove(),
        &[
            abs("/tasks/reader"),
            abs("/dev/null"),
            abs("/dev/tty"),
            abs("/dev/pts"),
            abs("/dev/ptmx")
        ]
    );
    assert_eq!(
        serde_json::to_value(&rules).unwrap()["executable"],
        serde_json::json!(programs)
    );
    assert_eq!(
        rules.readable(),
        Some(
            [
                abs("/lib/libraries"),
                abs("/usr/bin/cat"),
                abs("/lib/loader"),
                abs("/workspace"),
                abs("/repo/.git"),
                abs("/repo/.git/worktrees/reader"),
                abs("/agents/run-config"),
                abs("/agents/agent.sock"),
                abs("/agents/prompts")
            ]
            .as_slice()
        )
    );
    assert_eq!(
        rules.scopes(),
        &[
            SandboxScope::Signals,
            SandboxScope::AbstractSockets,
            SandboxScope::UnixPaths
        ]
    );
    assert_eq!(rules.connectable(), &[]);
}

#[test]
fn reader_system_grants_cannot_reopen_secrets_or_the_installation() {
    let task = TaskPlaces {
        worktree: None,
        task_dir: abs("/tasks/reader"),
        git_common_dir: None,
        git_worktree_dir: None,
        repo_checkout: None,
        agent: None,
        bus_dir: abs("/bus"),
        teammate_places: Vec::new(),
        teammate_entries: Vec::new(),
    };
    let env = RunEnvironment {
        home: abs("/home/user"),
        agents_home: abs("/agents"),
        temp_dir: abs("/tasks/reader/tmp"),
        path_dirs: Vec::new(),
        resolved_binaries: Vec::new(),
    };
    let agent = AgentSandboxConfig {
        cli: CliKind::Codex,
        mode: SandboxMode::Full,
        extra_writable: Vec::new(),
        extra_readable: Vec::new(),
        account_env: BTreeMap::new(),
        signing_key: None,
    };
    let rules = reader_rules_for_places(
        &task,
        &agent,
        &env,
        ReaderPlaces {
            programs: Vec::new(),
            readable: ["/", "/home/user/.ssh", "/agents", "/agents/records", "/lib/allowed"]
                .map(abs)
                .to_vec(),
        },
    );
    assert_eq!(
        rules.readable(),
        Some(
            [
                abs("/lib/allowed"),
                abs("/agents/run-config"),
                abs("/agents/agent.sock"),
                abs("/agents/prompts")
            ]
            .as_slice()
        )
    );
}
