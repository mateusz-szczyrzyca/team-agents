//! Security launches use the reviewed tip and an investigator outside the review pass.

use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::rounds::{Look, rig};
use crate::fixtures::{at, task, team_id, team_state};
use agent_core::state::{ItemPhase, PrNumber, PullRequest, SecurityState};

/// An approved item, a real scratch checkout and a local threat document.
fn approved(mode: &str) -> Daemon {
    let mut state = team_state();
    let id = "1.1".parse().unwrap();
    let branch: agent_core::ids::BranchName = "security-topic".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round("round-20261219-090000-test".parse().unwrap(), Some(id), at(0))
            .unwrap();
        team.advance_item(
            id,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: branch.clone(),
            },
        )
        .unwrap();
        team.advance_item(
            id,
            ItemPhase::InReview {
                pr: PullRequest {
                    number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
                    branch: branch.clone(),
                    opened_at: at(1),
                },
                reviews: vec![crate::fixtures::review("inv-codex", 4)],
            },
        )
        .unwrap();
        let reviews = {
            let mut item = team.item_mut(id).unwrap();
            item.submit_review(&task(4), agent_core::status::ReviewVerdict::Approve, at(2))
                .unwrap();
            let ItemPhase::InReview { reviews, .. } = item.phase() else {
                panic!("review phase")
            };
            reviews.clone()
        };
        team.advance_item(
            id,
            ItemPhase::Approved {
                pr: PullRequest {
                    number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
                    branch,
                    opened_at: at(1),
                },
                reviews,
            },
        )
        .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure(&format!("[security]\ncheck = \"{mode}\"\ndocument = \"threats.md\"\n"));
    std::fs::write(daemon.home.root().join("threats.md"), "Read every changed path.").unwrap();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "security-topic", None, "fixture\n");
    rig::git(&checkout, &["branch", "main"]);
    let head = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(
        &checkout,
        &["update-ref", "refs/team-agents/reviewed/security-topic", &head],
    );
    daemon
}

#[tokio::test]
async fn an_approved_item_starts_a_security_check_when_check_is_always() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref();
    assert_eq!(check.map(|check| &check.state), Some(&SecurityState::Running));
    let check = check.unwrap();
    assert_eq!(check.agent.as_ref().unwrap().as_str(), "inv-1");
    let (_, member) = team.find(check.task.as_ref().unwrap()).unwrap();
    assert_eq!(member.role(), Some(agent_core::kinds::Role::Security));
    assert_eq!(member.status(), agent_core::status::TaskStatus::Queued);
    let checkout = daemon.home.worktree_dir(team.repo(), check.task.as_ref().unwrap());
    assert_eq!(rig::git(&checkout, &["rev-parse", "HEAD"]), check.tip.as_str());
}

#[path = "scenarios.rs"]
mod scenarios;

#[path = "events.rs"]
pub(in crate::daemon::owner::rounds) mod events;

#[path = "request.rs"]
mod request;
