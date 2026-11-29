//! A soloist or a coordinator that reports `STATUS: FAILED` after it used a tool takes the same ladder as a member: a
//! new session, another agent of `[replacement] agents`, then the human. A merge conflict pass keeps its own escalation.

use agent_core::ids::TaskId;
use agent_core::state::{ItemPhase, MergeMode, State};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVE: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// Adds `table` to the configuration of `rig`, before the daemon starts.
fn configure(rig: &Rig, table: &str) {
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str(table);
    std::fs::write(rig.home.config_file(), config).unwrap();
}

/// Waits until `claude-2`, the replacement, holds `task` and has ended a run: at least the third of the task, after the
/// two of the agent that failed.
async fn replacement_ended_a_run(rig: &Rig, task: &TaskId, name: &str) -> State {
    rig.state_where("the replacement ended a run of the task", |state| {
        state.find_task(task).is_some_and(|found| {
            found.member.agent().name() == name
                && found.member.runs().len() >= 3
                && found.member.current_run().is_none()
        })
    })
    .await
}

/// The run of a soloist that fails with a tool call, the replacement `claude-2` that works, and two reviewers.
async fn solo_rig(scenario: &'static str) -> Rig {
    Rig::new(
        &[
            normal("claude-1", scenario),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVE),
            investigator("inv-r2", APPROVE),
        ],
        5,
        true,
    )
    .await
}

/// A coordinator `lead` that runs `scenario`, a member `claude-1` that works, the replacement `claude-2` and two
/// reviewers.
async fn team_rig(lead: super::rig::Agent) -> Rig {
    Rig::new(
        &[
            lead,
            normal("claude-1", "work"),
            normal("claude-2", "sleep"),
            investigator("inv-r1", APPROVE),
            investigator("inv-r2", APPROVE),
        ],
        5,
        true,
    )
    .await
}

// Rule: a soloist that reports FAILED after a tool call is started once more in a new session; its task is not failed.
#[tokio::test]
async fn a_solo_declared_failure_after_a_tool_call_goes_on_in_a_new_session() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "fail-first-tool:the second session says done"),
            investigator("inv-r1", APPROVE),
            investigator("inv-r2", APPROVE),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the second run to start", || rig.runs(&tasks[0]) >= 2)
        .await;
    let briefing = rig.prompt(&tasks[0], 2).await;
    let state = rig.state();
    rig.stop().await.unwrap();

    let solo = state.find_task(&tasks[0]).unwrap().member;
    assert_ne!(
        solo.status(),
        TaskStatus::Failed,
        "a declared failure is not the end of the task"
    );
    assert_ne!(
        solo.runs()[1].session(),
        solo.runs()[0].session(),
        "the second run is a new session"
    );
    assert_eq!(solo.renewals().map(agent_core::state::Renewals::used), Some(1));
    assert!(
        briefing.contains("`failed`"),
        "the briefing names the reason: {briefing}"
    );
}

// Rule: a soloist that reports FAILED after a tool call in its new session too is taken over by the first fitting agent
// of `[replacement] agents`, in the same worktree and on the same branch.
#[tokio::test]
async fn a_solo_declared_failure_that_fails_again_is_taken_over_by_another_agent_in_the_same_worktree() {
    let mut rig = solo_rig("fail-tool").await;
    configure(&rig, "[replacement]\nagents = [\"claude-2\"]\n");
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = replacement_ended_a_run(&rig, &tasks[0], "claude-2").await;
    let takeover = rig.prompt(&tasks[0], 3).await;
    let log = std::fs::read_to_string(rig.worktree(&tasks[0]).join(".fake-log")).unwrap();
    rig.stop().await.unwrap();

    let solo = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(
        solo.agent().name(),
        "claude-2",
        "the first fitting agent holds the task"
    );
    assert_eq!(solo.past_holders().len(), 1, "who held it is recorded");
    assert_eq!(solo.past_holders()[0].agent.name(), "claude-1");
    assert_eq!(solo.runs().len(), 3, "two failed runs of claude-1, one run of claude-2");
    assert!(
        takeover.contains("You are agent **claude-2**"),
        "the replacement is briefed: {takeover}"
    );
    assert!(
        takeover.contains("`failed`"),
        "the briefing gives the reason: {takeover}"
    );
    let branches: Vec<&str> = log.lines().filter_map(|line| line.split_whitespace().nth(2)).collect();
    assert_eq!(branches.len(), 3, "{log}");
    assert!(
        branches.iter().all(|branch| *branch == branches[0]) && branches[0].starts_with("agents/claude-1/"),
        "every run on the task's branch: {branches:?}"
    );
}

// Rule: a coordinator that reports FAILED after a tool call in its new session too is taken over by another agent; the
// new agent is the coordinator in the state and on the bus, and the member keeps its item and its branch.
#[tokio::test]
async fn a_coordinator_declared_failure_that_fails_again_is_taken_over_and_the_member_keeps_its_item() {
    let mut rig = team_rig(normal("claude-lead", "fail-tool")).await;
    configure(&rig, "[replacement]\nagents = [\"claude-2\"]\n");
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    let state = replacement_ended_a_run(&rig, &tasks[0], "claude-2").await;
    let bus = std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap();
    let branch = super::rig::git(&rig.worktree(&tasks[1]), &["rev-parse", "--abbrev-ref", "HEAD"]);
    rig.stop().await.unwrap();

    let coordinator = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(coordinator.agent().name(), "claude-2");
    assert_eq!(coordinator.past_holders()[0].agent.name(), "claude-lead");
    let bus: serde_json::Value = serde_json::from_str(&bus).unwrap();
    let members = bus["teams"].as_object().unwrap().values().next().unwrap()["members"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        members.contains(&"claude-2".to_owned()) && !members.contains(&"claude-lead".to_owned()),
        "the new coordinator has the task's name on the bus: {members:?}"
    );
    let member = state.find_task(&tasks[1]).unwrap().member;
    assert_eq!(member.agent().name(), "claude-1", "the member keeps its task");
    assert!(branch.trim().starts_with("agents/claude-1/"), "{branch}");
    assert!(
        state.team(&team).unwrap().item("1.1".parse().unwrap()).is_some(),
        "the item stays"
    );
}

/// Waits until `claude-2` holds `task` and its first run has started: the moment the takeover has been carried out.
async fn replacement_started_a_run(rig: &Rig, task: &TaskId) -> State {
    rig.state_where("the replacement started its first run", |state| {
        state
            .find_task(task)
            .is_some_and(|found| found.member.agent().name() == "claude-2" && found.member.runs().len() >= 3)
    })
    .await
}

/// The members of the first team of the bus's state.
fn bus_members(rig: &Rig) -> Vec<String> {
    let bus = std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap();
    let bus: serde_json::Value = serde_json::from_str(&bus).unwrap();
    bus["teams"].as_object().unwrap().values().next().unwrap()["members"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

// Rule: when a coordinator is taken over, the member that works keeps its item, as its assignee on its own branch, and the
// new coordinator has the task's name on the bus by the time its first run is seen.
#[tokio::test]
async fn a_coordinator_takeover_leaves_the_item_in_progress_with_its_member_and_renames_the_bus_member() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "fail-tool"),
            normal("claude-1", "sleep"),
            normal("claude-2", "sleep"),
            investigator("inv-r1", APPROVE),
            investigator("inv-r2", APPROVE),
        ],
        5,
        true,
    )
    .await;
    configure(&rig, "[replacement]\nagents = [\"claude-2\"]\n");
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    let started = replacement_started_a_run(&rig, &tasks[0]).await;
    let members_at_first_run = bus_members(&rig);
    let branch = super::rig::git(&rig.worktree(&tasks[1]), &["rev-parse", "--abbrev-ref", "HEAD"]);
    rig.stop().await.unwrap();

    assert!(
        members_at_first_run.contains(&"claude-2".to_owned())
            && !members_at_first_run.contains(&"claude-lead".to_owned()),
        "the new coordinator has the task's name on the bus at its first run: {members_at_first_run:?}"
    );
    let item = started.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    let ItemPhase::InProgress {
        assignee,
        branch: item_branch,
    } = item.phase()
    else {
        panic!("the member's item is still in progress: {:?}", item.phase());
    };
    assert_eq!(assignee.as_str(), "claude-1", "the member keeps its item");
    assert_eq!(
        item_branch.as_str(),
        branch.trim(),
        "the item stays on the branch the member works on"
    );
}

// Rule: when a coordinator is taken over, the round that is open keeps its identity and the pull request that delivers it
// (none yet: the coordinator failed before it published), as it was before the takeover.
#[tokio::test]
async fn a_coordinator_takeover_keeps_the_open_round_as_it_was() {
    let mut rig = team_rig(normal("claude-lead", "fail-tool")).await;
    configure(&rig, "[replacement]\nagents = [\"claude-2\"]\n");
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    let before = rig
        .state_where("a round is open", |state| {
            state
                .team(&team)
                .is_some_and(|team| team.open_rounds().next().is_some())
        })
        .await;
    let after = replacement_ended_a_run(&rig, &tasks[0], "claude-2").await;
    rig.stop().await.unwrap();

    let rounds = |state: &State| {
        state
            .team(&team)
            .unwrap()
            .open_rounds()
            .map(|round| (round.id().clone(), round.delivered_by().cloned()))
            .collect::<Vec<_>>()
    };
    let first = rounds(&before);
    assert!(!first.is_empty(), "a round was open");
    assert!(
        first.iter().all(|opened| rounds(&after).contains(opened)),
        "every round that was open stays open, with its pull request: {first:?} then {:?}",
        rounds(&after)
    );
}

/// The pull request an item carries in its phase, when the phase has one.
fn item_pull_request(state: &State, team: &agent_core::ids::TeamId) -> Option<agent_core::state::PullRequest> {
    match state.team(team)?.item("1.1".parse().unwrap())?.phase() {
        ItemPhase::InReview { pr, .. } | ItemPhase::Fixing { pr, .. } | ItemPhase::Approved { pr, .. } => {
            Some(pr.clone())
        }
        ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => None,
    }
}

/// Asserts that the fix pass of item 1.1 of `team` is the same in `sent_back` (the reviews just sent the item back) and in
/// `started` (the replacement's first run): its reviews, and its phase with branch and pull request.
fn assert_fix_pass_kept(team: &agent_core::ids::TeamId, sent_back: &State, started: &State) {
    let fix_passes = |state: &State| {
        state
            .team(team)
            .unwrap()
            .item("1.1".parse().unwrap())
            .unwrap()
            .fix_passes()
            .to_vec()
    };
    let reviews_before = fix_passes(sent_back);
    assert!(
        !reviews_before.is_empty() && reviews_before.iter().all(|pass| !pass.requested_by.is_empty()),
        "the fix pass keeps the reviews that asked for changes: {reviews_before:?}"
    );
    assert_eq!(
        fix_passes(started),
        reviews_before,
        "the takeover leaves the reviews of the fix pass as they were"
    );
    let phase_of = |state: &State| {
        state
            .team(team)
            .unwrap()
            .item("1.1".parse().unwrap())
            .unwrap()
            .phase()
            .clone()
    };
    // The fix is the coordinator's own: the item moves to its new holder, with its branch and its pull request.
    let (
        ItemPhase::Fixing {
            assignee: old,
            branch: old_branch,
            pr: old_pr,
        },
        ItemPhase::Fixing {
            assignee: new,
            branch: new_branch,
            pr: new_pr,
        },
    ) = (phase_of(sent_back), phase_of(started))
    else {
        panic!("the item is in its fix pass before and after the takeover");
    };
    assert_eq!((old.as_str(), new.as_str()), ("claude-lead", "claude-2"));
    assert_eq!(
        (new_branch, new_pr),
        (old_branch, old_pr),
        "the fix pass keeps its branch and its pull request"
    );
}

// Rule: a coordinator that published the team's pull request and then fails in the fix pass is taken over with the pull
// request intact: the item carries the same pull request and the rounds are as they were after the takeover, the pending rename on the
// bus is done before the new coordinator's first run is seen, and the new coordinator has the task's name there.
#[tokio::test]
async fn a_coordinator_takeover_keeps_the_published_pull_request_and_renames_the_bus_member_before_its_first_run() {
    const CHANGES: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7";
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep,integrate,fail-tool"),
            normal("claude-1", "work"),
            normal("claude-2", "sleep"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", CHANGES),
        ],
        5,
        true,
    )
    .await;
    configure(&rig, "[replacement]\nagents = [\"claude-2\"]\n");
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    let published = rig
        .state_where("the team's pull request is published", |state| {
            item_pull_request(state, &team).is_some()
        })
        .await;
    let sent_back = rig
        .state_where("the reviews sent the item back to its team", |state| {
            state
                .team(&team)
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Fixing { .. }) && !item.fix_passes().is_empty())
        })
        .await;
    let member_head_before = super::rig::git(&rig.worktree(&tasks[1]), &["rev-parse", "HEAD"]);
    let started = rig
        .state_where("the replacement started its first run", |state| {
            state
                .find_task(&tasks[0])
                .is_some_and(|found| found.member.agent().name() == "claude-2" && found.member.current_run().is_some())
        })
        .await;
    let members_at_first_run = bus_members(&rig);
    let member_head_after = super::rig::git(&rig.worktree(&tasks[1]), &["rev-parse", "HEAD"]);
    rig.stop().await.unwrap();

    assert_eq!(
        member_head_after, member_head_before,
        "the member's branch is where it was before the takeover"
    );
    let pr = item_pull_request(&published, &team).unwrap();
    assert_eq!(
        item_pull_request(&started, &team),
        Some(pr.clone()),
        "the item keeps the pull request"
    );
    assert_fix_pass_kept(&team, &sent_back, &started);
    let rounds = |state: &State| {
        state
            .team(&team)
            .unwrap()
            .rounds()
            .iter()
            .map(|round| (round.id().clone(), round.is_open(), round.delivered_by().cloned()))
            .collect::<Vec<_>>()
    };
    assert!(
        rounds(&published).iter().any(|(_, open, _)| *open),
        "a round is open when the pull request is published"
    );
    assert_eq!(
        rounds(&started),
        rounds(&published),
        "the takeover leaves the rounds as they were"
    );
    assert!(
        started.pending_team_replaces().is_empty(),
        "the bus rename is done when the first run of the new coordinator is seen"
    );
    assert!(
        members_at_first_run.contains(&"claude-2".to_owned())
            && !members_at_first_run.contains(&"claude-lead".to_owned()),
        "the new coordinator has the task's name on the bus: {members_at_first_run:?}"
    );
}

// Rule: the task of an investigator coordinator goes to a normal agent when no investigator of the list can take it.
#[tokio::test]
async fn an_investigator_coordinator_is_taken_over_by_a_normal_agent() {
    let mut rig = team_rig(investigator("inv-lead", "fail-tool")).await;
    configure(&rig, "[replacement]\nagents = [\"claude-2\"]\n");
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    let state = replacement_ended_a_run(&rig, &tasks[0], "claude-2").await;
    rig.stop().await.unwrap();

    let coordinator = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(coordinator.agent().name(), "claude-2");
    assert_eq!(coordinator.past_holders()[0].agent.name(), "inv-lead");
}

// Rule: with nobody to take it over, a soloist whose new session fails too fails, and the human is told once.
#[tokio::test]
async fn a_solo_declared_failure_with_nobody_to_take_it_fails_with_one_notice() {
    let mut rig = solo_rig("fail-tool").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.notification_with("ended with STATUS: FAILED").await;
    let state = rig.status_is(&tasks[0], TaskStatus::Failed).await;
    let told = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("ended with STATUS: FAILED"))
        .count();
    rig.stop().await.unwrap();

    let solo = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(solo.runs().len(), 2, "the failed run and its new session");
    assert_eq!(solo.agent().name(), "claude-1");
    assert_eq!(told, 1, "the human is told once");
}

// Rule: `[replacement] mode = "off"` keeps a declared failure of a soloist and of a coordinator final.
#[tokio::test]
async fn mode_off_keeps_a_solo_and_a_coordinator_declared_failure_final() {
    for coordinator in [false, true] {
        let mut rig = if coordinator {
            team_rig(normal("claude-lead", "fail-tool")).await
        } else {
            solo_rig("fail-tool").await
        };
        configure(&rig, "[replacement]\nmode = \"off\"\nagents = [\"claude-2\"]\n");
        rig.start().await;
        let (_, tasks) = if coordinator {
            rig.run(
                &["claude-lead", "claude-1"],
                ONE,
                MergeMode::Autopilot,
                Some("claude-lead"),
            )
            .await
        } else {
            rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await
        };

        let state = rig.status_is(&tasks[0], TaskStatus::Failed).await;
        rig.stop().await.unwrap();

        let task = state.find_task(&tasks[0]).unwrap().member;
        assert_eq!(
            task.runs().len(),
            1,
            "coordinator {coordinator}: the failed run is not started again"
        );
        assert_eq!(
            task.past_holders().len(),
            0,
            "coordinator {coordinator}: nothing is handed over"
        );
    }
}

// Rule: a coordinator that reports FAILED in a merge conflict pass is not sent up the ladder: the conflict path takes
// it — there is no new session, and the human is asked once the passes and the investigator are spent.
#[tokio::test]
async fn a_coordinator_declared_failure_in_a_conflict_pass_keeps_the_conflict_path() {
    use super::fake_github::MergeAnswer;
    use super::rig::git;

    let answer = "conflict-investigator:inv-done:Resolve the conflict";
    let mut rig = Rig::new(
        &[
            normal(
                "claude-lead",
                "integrate,integrate,merge-base,merge-base,merge-base,fail-tool,ask-here",
            ),
            normal("claude-1", "work"),
            investigator("inv-r1", answer),
            investigator("inv-r2", answer),
        ],
        5,
        true,
    )
    .await;
    rig.github.answer_merges(MergeAnswer::Refuse(405));
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    let lead = tasks[0].clone();
    for pass in 1..=3 {
        rig.wait_for("next conflict run", || rig.runs(&lead) > 2 + pass).await;
        std::fs::write(rig.repo.join("base-file.txt"), format!("base pass {pass}\n")).unwrap();
        git(&rig.repo, &["add", "base-file.txt"]);
        git(&rig.repo, &["commit", "-q", "-m", "Move the base for the next pass"]);
        git(
            &rig.repo,
            &["push", "-q", rig.origin.to_str().unwrap(), "HEAD:refs/heads/main"],
        );
        std::fs::write(rig.worktree(&lead).join(".fake-base-ready"), "").unwrap();
    }

    rig.status_is(&lead, TaskStatus::Questions).await;
    let prompt = std::fs::read_to_string(rig.worktree(&lead).join(".fake-prompt-7")).unwrap();
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(
        prompt.contains("Merge conflict on pull request #1 needs the human"),
        "{prompt}"
    );
    let coordinator = state.find_task(&lead).unwrap().member;
    assert_eq!(coordinator.agent().name(), "claude-lead");
    assert_eq!(
        coordinator.renewals(),
        None,
        "no new session for a failure in a conflict pass"
    );
    assert_eq!(coordinator.past_holders().len(), 0);
}
