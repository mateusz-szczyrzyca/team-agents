//! A failed `before_task_closes` check with `on_fail = "follow_up_task"` starts a follow-up team: its task list is the
//! file named by `follow_up` with the check's output quoted in its brief, it has the same agents, and the accepting
//! team is done, accepted by that follow-up.

use agent_core::ids::TeamId;
use agent_core::state::{Acceptance, AcceptanceBy, MergeMode, State};

use super::rig::{ONE, Rig, investigator, normal};

/// A rig whose lead finishes one item and whose two reviewers approve it.
async fn autopilot_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// The follow-up team that `source` started, if the state holds one.
fn follow_up_team(state: &State, source: &TeamId) -> Option<TeamId> {
    state
        .teams()
        .iter()
        .find(|team| team.follow_up_of() == Some(source))
        .map(|team| team.id().clone())
}

#[tokio::test]
async fn a_failed_acceptance_with_a_follow_up_starts_a_team_with_the_file_and_the_output() {
    let mut rig = autopilot_rig().await;
    let script = "for i in $(seq 1 40); do echo \"site-line-$i\"; done; exit 3";
    let run = serde_json::to_string(script).unwrap();
    rig.write_rules(&format!(
        "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n  {{ name = \"site\", run = [\"sh\", \"-c\", {run}], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }},\n]\n"
    ));
    let rules = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("fix-site.md"),
        "Repair the site.\n1. Fix the site build\n[ ] 1.1 Find the broken link\n",
    )
    .unwrap();
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = rig
        .state_where("a follow-up team that accepts the source team", |state| {
            follow_up_team(state, &team).is_some_and(|follow| {
                state.team(&team).is_some_and(|source| {
                    matches!(
                        source.acceptance(),
                        Some(Acceptance::Accepted { by: AcceptanceBy::FollowUp(id), .. }) if *id == follow
                    )
                })
            })
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();

    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    assert!(list.starts_with("Repair the site.\n"), "{list}");
    assert!(
        list.ends_with("1. Fix the site build\n[ ] 1.1 Find the broken link\n"),
        "{list}"
    );
    assert!(
        list.contains(&format!("Follow-up of team {team}: check site failed on ")),
        "{list}"
    );
    assert!(list.contains("    > site-line-40\n"), "{list}");
    assert!(
        !list.contains("    > site-line-10\n"),
        "only the last 30 lines are quoted: {list}"
    );
    let names = |id: &TeamId| -> Vec<String> {
        state
            .team(id)
            .unwrap()
            .crew()
            .roster()
            .iter()
            .map(|(_, member)| member.agent().name().to_string())
            .collect()
    };
    assert_eq!(names(&follow), names(&team), "the follow-up has the same agents");
    rig.stop().await.unwrap();
}
