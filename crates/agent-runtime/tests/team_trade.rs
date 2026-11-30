//! Task trades through the real bus and validation of its command output.

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    use agent_core::ids::{AgentName, TeamId};
    use agent_runtime::agentbus::{
        AgentBus, AgentBusError, BusCommand, BusTier, FailureClass, MemberState, NewMember, NewTeam,
    };

    /// Creates an isolated bus binary, directory and team with distinct task bindings.
    async fn fixture() -> (tempfile::TempDir, AgentBus, TeamId, AgentName, AgentName) {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agentbus");
        let built = tokio::time::timeout(
            Duration::from_secs(60),
            tokio::process::Command::new("go")
                .args(["build", "-o"])
                .arg(&binary)
                .arg(".")
                .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus"))
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8(built.stderr).unwrap());
        let bus = AgentBus::new(
            binary.to_str().unwrap().parse().unwrap(),
            dir.path().to_str().unwrap().parse().unwrap(),
        );
        let team: TeamId = "team-20261130-083500-ab12".parse().unwrap();
        let a: AgentName = "claude-1".parse().unwrap();
        let b: AgentName = "codex-1".parse().unwrap();
        let mut members = BTreeMap::new();
        for (name, suffix, tier, state) in [
            (&a, "aaa1", BusTier::Normal, MemberState::Active),
            (&b, "bbb2", BusTier::Worker, MemberState::Sleeping),
        ] {
            members.insert(
                name.clone(),
                NewMember {
                    task: format!("task-20261130-083500-{suffix}").parse().unwrap(),
                    branch: format!("agents/{suffix}").parse().unwrap(),
                    worktree: dir.path().join(suffix).to_str().unwrap().parse().unwrap(),
                    tier,
                    state,
                    provider: Some(suffix.to_owned()),
                },
            );
        }
        bus.team_create(&NewTeam {
            id: team.clone(),
            repo: "example".parse().unwrap(),
            lead: Some(a.clone()),
            members,
        })
        .await
        .unwrap();
        (dir, bus, team, a, b)
    }

    #[tokio::test]
    async fn team_trade_swaps_bindings_returned_by_team_get() {
        let (_dir, bus, team, a, b) = fixture().await;
        let before = bus.team_get(&team).await.unwrap();
        let mut want = before.clone();
        let first = before.members.get(&a).unwrap();
        let second = before.members.get(&b).unwrap();
        let swapped_a = want.members.get_mut(&a).unwrap();
        swapped_a.task = second.task.clone();
        swapped_a.branch = second.branch.clone();
        swapped_a.worktree = second.worktree.clone();
        let swapped_b = want.members.get_mut(&b).unwrap();
        swapped_b.task = first.task.clone();
        swapped_b.branch = first.branch.clone();
        swapped_b.worktree = first.worktree.clone();

        bus.team_trade(&team, &a, &b).await.unwrap();

        assert_eq!(bus.team_get(&team).await.unwrap(), want);
    }

    #[tokio::test]
    async fn team_trade_preserves_not_found_for_an_unknown_member() {
        let (_dir, bus, team, a, _b) = fixture().await;
        let missing = "gemini-1".parse().unwrap();

        let error = bus.team_trade(&team, &a, &missing).await.unwrap_err();

        assert!(matches!(
            error,
            AgentBusError::Failed {
                command: BusCommand::TeamTrade,
                class: FailureClass::NotFound,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn team_trade_checks_the_exact_trade_acknowledgement() {
        for (output, accepted) in [
            ("TRADED claude-1 codex-1", true),
            ("TRADED codex-1 claude-1", false),
            ("", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("agentbus");
            std::fs::write(&program, format!("#!/bin/sh\nprintf '%s\\n' '{output}'\n")).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            let bus = AgentBus::new(
                program.to_str().unwrap().parse().unwrap(),
                dir.path().to_str().unwrap().parse().unwrap(),
            );
            let result = bus
                .team_trade(
                    &"team-20261130-083500-ab12".parse().unwrap(),
                    &"claude-1".parse().unwrap(),
                    &"codex-1".parse().unwrap(),
                )
                .await;
            if accepted {
                result.unwrap();
            } else {
                assert!(matches!(
                    result.unwrap_err(),
                    AgentBusError::Unexpected {
                        command: BusCommand::TeamTrade,
                        ..
                    }
                ));
            }
        }
    }
}
