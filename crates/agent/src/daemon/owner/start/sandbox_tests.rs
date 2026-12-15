//! Tests for sandbox-dependent `agentbus serve` flags in daemon run startup.

use std::str::FromStr;

use agent_core::cli::McpServerKind;
use agent_core::config::Config;
use agent_core::ids::{AgentName, BranchName, InvestigatorName};
use agent_core::kinds::Role;
use agent_core::state::Participant;

use super::super::fixture::{Daemon, pair_state};
use super::{Context, mcp_servers};
use crate::fixtures::task;

async fn agentbus_args_for_config(transform: impl FnOnce(String) -> String) -> Vec<String> {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let base = std::fs::read_to_string(daemon.home.config_file()).expect("read config");
    std::fs::write(daemon.home.config_file(), transform(base)).expect("write config");
    let (owner, _sinks) = daemon.bare_owner().await;
    let found = state.find_task(&task(1)).expect("task 1 exists");
    let ctx = Context {
        state: &state,
        settings: &owner.parts.settings,
        texts: &owner.parts.texts,
        team_texts: &owner.parts.team_texts,
        question_texts: &owner.parts.question_texts,
        rules: &owner.parts.rules,
        home: &daemon.home,
        clock: &owner.parts.clock,
        why: None,
        autopilot: None,
        checks: None,
    };
    let branch = BranchName::from_str("agents/claude-1/task-1").expect("branch");
    let working = daemon.home.root().join("wt");
    let servers = mcp_servers(&ctx, found.team, found.member, Role::Member, &working, &branch).expect("mcp_servers");
    let bus = servers.get(&McpServerKind::Agentbus).expect("agentbus server");
    bus.args().as_slice().to_vec()
}

#[tokio::test]
async fn daemon_keeps_workspace_scanning_in_every_sandbox_mode() {
    let off_args = agentbus_args_for_config(|base| format!("{base}\n[sandbox]\nmode = \"off\"\n")).await;
    assert!(
        !off_args.iter().any(|arg| arg == "--skip-workspace-scan"),
        "mode off must not pass --skip-workspace-scan: {off_args:?}"
    );

    let writes_args = agentbus_args_for_config(|base| format!("{base}\n[sandbox]\nmode = \"writes\"\n")).await;
    assert!(
        !writes_args.iter().any(|arg| arg == "--skip-workspace-scan"),
        "mode writes must not pass --skip-workspace-scan: {writes_args:?}"
    );

    let full_args = agentbus_args_for_config(|base| format!("{base}\n[sandbox]\nmode = \"full\"\n")).await;
    assert!(
        !full_args.iter().any(|arg| arg == "--skip-workspace-scan"),
        "mode full must not pass --skip-workspace-scan: {full_args:?}"
    );

    // Per-agent override to full wins over global writes.
    let agent = pair_state()
        .find_task(&task(1))
        .expect("task 1")
        .member
        .agent()
        .name()
        .to_owned();
    let header = format!("[agents.{agent}]");
    let override_args = agentbus_args_for_config(|base| {
        let updated = base.replacen(&header, &format!("{header}\nsandbox = \"full\""), 1);
        format!("{updated}\n[sandbox]\nmode = \"writes\"\n")
    })
    .await;
    assert!(
        !override_args.iter().any(|arg| arg == "--skip-workspace-scan"),
        "per-agent full override must not pass --skip-workspace-scan: {override_args:?}"
    );
}

/// The sandboxed flag of each kind of participant under `toml`, which holds the global mode and the agents.
fn sandboxed_flags(toml: &str) -> [bool; 4] {
    let config = Config::from_toml_str(toml).expect("parse config");
    let normal = AgentName::from_str("claude-1").expect("agent");
    let overridden = AgentName::from_str("claude-2").expect("agent");
    let investigator = InvestigatorName::from_str("inv-1").expect("investigator");
    [
        super::sandboxed_run(&config, &Participant::Normal(normal.clone())),
        super::sandboxed_run(&config, &Participant::Worker(normal)),
        super::sandboxed_run(&config, &Participant::Normal(overridden)),
        super::sandboxed_run(&config, &Participant::Investigator(investigator)),
    ]
}

#[test]
fn sandboxed_run_follows_the_effective_mode_of_each_participant() {
    let agents = "[agents.claude-1]\ncli = \"claude\"\n[agents.claude-2]\ncli = \"claude\"\nsandbox = \"full\"\n\
        [investigators.inv-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\", \"claude-2\"]\n\
        [binaries]\nclaude = \"/usr/bin/true\"\n";
    // Global mode off: only the agent with its own `full` override is sandboxed.
    assert_eq!(
        sandboxed_flags(&format!("{agents}[sandbox]\nmode = \"off\"\n")),
        [false, false, true, false],
        "mode off with one agent overridden to full"
    );
    // Global mode writes: every participant is sandboxed.
    assert_eq!(
        sandboxed_flags(&format!("{agents}[sandbox]\nmode = \"writes\"\n")),
        [true, true, true, true],
        "mode writes sandboxes every participant"
    );
}
