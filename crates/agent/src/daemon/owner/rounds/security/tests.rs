//! Security launches use the reviewed tip and an investigator outside the review pass.

use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::rounds::{Look, rig};
use crate::fixtures::{at, task, team_id, team_state};
use agent_core::decide::wait::{Obligation, Waiting};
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

/// Replaces the `[security]` block that [`approved`] appended, and drops its only investigator, so that no
/// investigator is free for a check.
fn without_investigators(daemon: &Daemon, security: &str) {
    let path = daemon.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let base = text
        .split("[security]")
        .next()
        .unwrap()
        .replace("[investigators.inv-1]\ncli = \"claude\"\n", "");
    std::fs::write(&path, format!("{base}{security}")).unwrap();
}

/// Commits `file` on the security branch of [`approved`] above `origin/main`, and reviews that new tip.
fn change_on_approved_branch(daemon: &Daemon, file: &str) {
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    let base = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(&checkout, &["update-ref", "refs/remotes/origin/main", &base]);
    let path = checkout.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "changed\n").unwrap();
    rig::git(&checkout, &["add", file]);
    rig::git(&checkout, &["commit", "-q", "-m", "Change a file"]);
    let tip = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(
        &checkout,
        &["update-ref", "refs/team-agents/reviewed/security-topic", &tip],
    );
}

#[tokio::test]
async fn paths_mode_skips_a_diff_outside_the_paths_and_logs_it() {
    let daemon = approved("paths");
    change_on_approved_branch(&daemon, "docs/notes.md");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    let checkout = daemon.home.worktree_dir(team.repo(), &task(1));
    assert_eq!(check.state, SecurityState::Skipped);
    assert_eq!(check.tip.as_str(), rig::git(&checkout, &["rev-parse", "HEAD"]));
    assert_eq!(check.task, None);
}

#[tokio::test]
async fn paths_mode_checks_a_diff_touching_a_path() {
    let daemon = approved("paths");
    change_on_approved_branch(&daemon, "crates/agent-core/src/sandbox.rs");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    assert_eq!(check.state, SecurityState::Running);
    assert!(check.task.is_some());
}

#[tokio::test]
async fn no_free_checker_says_waits_for_a_free_security_checker() {
    let daemon = approved("always");
    without_investigators(&daemon, "[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_eq!(
        owner.round_obligation(team, round),
        Some(Obligation::FreeSecurityChecker)
    );
    assert_eq!(
        Waiting::For(Obligation::FreeSecurityChecker).text().trim(),
        "a free security checker"
    );
}

#[tokio::test]
async fn a_running_check_says_waits_for_the_security_check() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_eq!(owner.round_obligation(team, round), Some(Obligation::Security));
    assert_eq!(Waiting::For(Obligation::Security).text().trim(), "the security check");
}
