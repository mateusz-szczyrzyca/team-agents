//! Unit tests for delivery claim verification across publication modes.

use agent_core::config::PublicationMode;
use agent_core::ids::{ItemId, RoundId};
use agent_core::state::{Crew, ItemPhase, MergeMode, NewRun, State, TaskListText, Team, TeamMembers};
use agent_core::status::TaskStatus;

use super::*;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{LIST, at, investigator, member, normal, pr, repo, run, task, team_id, worker};

fn state_for_mode(mode: PublicationMode) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![member(3, worker("glm-1"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    team.record_publication(mode);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    let round: RoundId = "round-20261205-010000-dlv1".parse().unwrap();
    let item: ItemId = "1.1".parse().unwrap();
    {
        let mut found = state.team_mut(&team_id(0)).unwrap();
        found.open_round(round.clone(), Some(item), at(10)).unwrap();
        found
            .advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: "agents/claude-1/task-2-1.1".parse().unwrap(),
                },
            )
            .unwrap();
        found
            .begin_run(
                &task(1),
                NewRun {
                    id: run(1),
                    at: at(11),
                    session: None,
                    rounds: vec![round],
                },
            )
            .unwrap();
        let (_, mut lead) = found.find_mut(&task(1)).unwrap();
        lead.transition(TaskStatus::Running).unwrap();
    }
    state
}

#[tokio::test]
async fn check_delivery_claim_refuses_per_item_team() {
    let state = state_for_mode(PublicationMode::PerItem);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let err = owner
        .check_delivery_claim(&task(1), &team_id(0), pr(1).number)
        .await
        .expect_err("delivery claims are refused on a PerItem team");

    assert!(matches!(err, ClaimError::PerItemTeam), "got {err:?}");
    assert_eq!(
        error_chain(&err),
        "this team publishes each item from its own branch; nothing is delivered through another pull request"
    );
}

#[tokio::test]
async fn check_delivery_claim_keeps_existing_result_for_integration_team() {
    let state = state_for_mode(PublicationMode::Integration);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let err = owner
        .check_delivery_claim(&task(1), &team_id(0), pr(1).number)
        .await
        .expect_err("unknown PR is refused on an Integration team");

    assert!(
        matches!(
            err,
            ClaimError::Team(agent_core::state::DeliverRoundError::NoTeamPr { number }) if number == pr(1).number
        ),
        "got {err:?}"
    );
}

/// Builds an actual two-commit squash with a team-local receipt.
async fn published_squash() -> (tempfile::TempDir, agent_runtime::git::Git, Team) {
    let dir = tempfile::tempdir().unwrap();
    let git_cmd = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["commit", "--allow-empty", "-qm", "Base"],
        vec!["switch", "-qc", "item"],
    ] {
        git_cmd(&args);
    }
    for name in ["内容.txt", "second.txt"] {
        std::fs::write(dir.path().join(name), name).unwrap();
        git_cmd(&["add", "."]);
        git_cmd(&["commit", "-qm", name]);
    }
    git_cmd(&["switch", "-q", "main"]);
    git_cmd(&["merge", "--squash", "item"]);
    git_cmd(&["commit", "-qm", "Squash"]);
    let git = agent_runtime::git::Git::new(
        dir.path().to_str().unwrap().parse().unwrap(),
        agent_runtime::git::CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    );
    let mut value: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../agent-core/tests/fixtures/team-before-merge-receipts.json"
    ))
    .unwrap();
    value["items"][1]["phase"]["completion"]["merged_head"] =
        serde_json::json!(git.rev_parse(&Revision::Branch("item".parse().unwrap())).await.unwrap());
    value["items"][1]["phase"]["completion"]["merge_commit"] =
        serde_json::json!(git.rev_parse(&Revision::Head).await.unwrap());
    (dir, git, serde_json::from_value(value).unwrap())
}

#[tokio::test]
async fn published_delivery_accepts_only_the_same_teams_recorded_squash() {
    let (_dir, git, team) = published_squash().await;
    let item = "item".parse().unwrap();
    let base = Revision::Branch("main".parse().unwrap());
    let head = git.rev_parse(&base).await.unwrap();
    let result = verify_published_tip(&git, &item, &base, &head, &team).await;
    assert!(
        matches!(result, Ok(())),
        "recorded squash must be delivered: {result:?}"
    );
    let legacy: Team = serde_json::from_str(include_str!(
        "../../../../../../agent-core/tests/fixtures/team-before-merge-receipts.json"
    ))
    .unwrap();
    assert!(matches!(
        verify_published_tip(&git, &item, &base, &head, &legacy).await,
        Err(DeliveryGitError::OwnCommits)
    ));
}
