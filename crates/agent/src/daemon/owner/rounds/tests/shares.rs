//! The shares of a team's items, given out, reminded and returned by the team look. A coordinator (task 1, `inv-1`), a
//! member that holds item 1.1 (task 2, `claude-1`) and a free member (task 3, `claude-2`) work through the real
//! `agentbus`; the tests move the clock of the daemon, never the wall clock.

use std::collections::BTreeSet;
use std::sync::Arc;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::ids::{ItemId, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{
    Crew, ItemPhase, MergeMode, ReturnReason, RunEnd, ShareState, State, TaskListText, Team, TeamMembers,
};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_core::task_list::ShareId;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Setup};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::rig::git;
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, agentbus_binary};
use crate::daemon::owner::teams::Look;
use crate::fixtures::{at, investigator, member, normal, pr, repo, task, team_id};
use agent_runtime::agentbus::{BusTier, MemberState, NewMember, NewTeam};

/// The task list of the team: item 1.1 has two shares, item 1.2 none.
const LIST: &str = "\
Two shares of one item.

1. Work
[ ] 1.1 Rewrite the merge step
    Do it.
    Expected result:
    - about 300 lines
    Checks:
    - run it
    Share: check every claim of this item
    Share: write the rig tests
[ ] 1.2 Another item
    Do it.
    Expected result:
    - it works
    Checks:
    - run it
";

/// A team of the coordinator `inv-1` and the members `claude-1` and `claude-2`, with no item in progress.
fn team_state() -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-1")),
        members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// The team of [`team_state`] with the task list `list` instead of [`LIST`].
fn team_state_with_list(list: &str) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-1")),
        members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list.to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// Puts item `item` in progress, worked on by `assignee` on its own branch.
fn work_on(state: &mut State, item: &str, assignee: &str) {
    let mut team = state.team_mut(&team_id(0)).unwrap();
    let round = format!("round-20261111-153101-s{}", item.replace('.', "t"));
    let branch = format!("agents/{assignee}/{item}");
    team.open_round(round.parse().unwrap(), Some(item.parse::<ItemId>().unwrap()), at(1))
        .unwrap();
    team.advance_item(
        item.parse::<ItemId>().unwrap(),
        ItemPhase::InProgress {
            assignee: assignee.parse().unwrap(),
            branch: branch.parse().unwrap(),
        },
    )
    .unwrap();
}

/// Opens the team on the bus, as the daemon does when it creates a team: the coordinator and the two members, each in
/// its own task.
async fn create_bus(owner: &Owner) {
    create_bus_with(owner, &[("inv-1", 1), ("claude-1", 2), ("claude-2", 3)]).await;
}

/// Opens the team on the bus with the agents `members`, each in the task of its number; an agent left out of the bus
/// cannot be sent a message.
async fn create_bus_with(owner: &Owner, members: &[(&str, u32)]) {
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("inv-1".parse().unwrap()),
            members: members
                .iter()
                .map(|&(name, n)| {
                    (
                        name.parse().unwrap(),
                        NewMember {
                            task: task(n),
                            branch: format!("agents/{name}/task-{n}").parse().unwrap(),
                            worktree: owner
                                .parts
                                .store
                                .home()
                                .worktree_dir(&repo(), &task(n))
                                .to_str()
                                .unwrap()
                                .parse()
                                .unwrap(),
                            tier: BusTier::Normal,
                            state: MemberState::Active,
                            provider: None,
                        },
                    )
                })
                .collect(),
        })
        .await
        .unwrap();
}

/// One look of the team at its shares, as the team look makes it.
async fn look(owner: &mut Owner) {
    let mut look = Look::default();
    owner
        .look_at_shares(&team_id(0), &mut look)
        .await
        .expect("the look at the shares is decided");
}

/// Runs the team's own look, as the daemon does: the items are assigned first, then the shares are looked at.
async fn team_look(owner: &mut Owner) {
    owner.look_after(&team_id(0)).await.expect("the team look is decided");
}

/// The state the owner holds for share `id`, such as `1.1#1`; `None` when the team records no such share.
fn share(owner: &Owner, id: &str) -> Option<ShareState> {
    let id: ShareId = id.parse().unwrap();
    owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .shares()
        .iter()
        .find(|record| record.id() == id)
        .map(|record| record.state().clone())
}

/// The chats the harness put on the bus, as (recipient, text), oldest first.
fn chats(daemon: &Daemon) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(daemon.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus")
        .map(|message| {
            (
                message["to"].as_str().unwrap().to_owned(),
                message["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_share_is_given_to_the_free_member_and_the_holder_is_told() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    look(&mut owner).await;
    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
        "the free member holds the first share"
    );
    let sent = chats(&daemon);
    assert!(
        sent.iter()
            .any(|(to, text)| to == "claude-2" && text.contains("1.1#1") && text.contains("share-1.1-1.md")),
        "the member is given the share and its file: {sent:?}"
    );
    assert!(
        sent.iter()
            .any(|(to, text)| to == "claude-1" && text.contains("1.1#1") && text.contains("claude-2")),
        "the holder is told who does the share: {sent:?}"
    );
}

#[tokio::test]
async fn the_second_share_waits_while_the_only_free_member_has_one() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    look(&mut owner).await;
    look(&mut owner).await;
    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#2"), Some(ShareState::Waiting { .. })),
        "the second share waits: its only free member has the first"
    );
}

#[tokio::test]
async fn a_share_not_answered_is_reminded_once_and_then_returned_to_the_holder() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
    look(&mut owner).await;

    daemon.clock.advance(time::Duration::minutes(61));
    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Given { reminded: true, .. })),
        "the member is reminded after one period"
    );
    assert!(
        matches!(
            share(&owner, "1.1#2"),
            Some(ShareState::Returned {
                why: ReturnReason::NoFreeMember,
                ..
            })
        ),
        "the second share goes back after one period without a free member"
    );
    let reminders = chats(&daemon)
        .into_iter()
        .filter(|(to, text)| to == "claude-2" && text.contains("one period ago"))
        .count();
    assert_eq!(reminders, 1, "the member is reminded once");

    daemon.clock.advance(time::Duration::minutes(60));
    look(&mut owner).await;

    assert!(
        matches!(
            share(&owner, "1.1#1"),
            Some(ShareState::Returned {
                why: ReturnReason::NotAnswered,
                ..
            })
        ),
        "the share is returned after two periods without an answer"
    );
    let returned = chats(&daemon);
    assert!(
        returned
            .iter()
            .any(|(to, text)| to == "claude-1" && text.contains("1.1#1") && text.contains("Do it yourself")),
        "the holder is told to do the share itself: {returned:?}"
    );
}

#[tokio::test]
async fn the_member_of_a_returned_share_is_told_it_is_no_longer_needed() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
    look(&mut owner).await;
    daemon.clock.advance(time::Duration::minutes(61));
    look(&mut owner).await;
    daemon.clock.advance(time::Duration::minutes(60));
    look(&mut owner).await;

    let told = chats(&daemon);
    assert!(
        told.iter()
            .any(|(to, text)| to == "claude-2" && text.contains("1.1#1") && text.contains("no longer needed")),
        "the member is told its share is no longer needed: {told:?}"
    );
    assert!(
        !told
            .iter()
            .any(|(to, text)| to == "claude-2" && text.contains("comes back to you")),
        "the member is not told the share comes back to it: {told:?}"
    );
}

#[tokio::test]
async fn a_refused_chat_leaves_the_share_waiting_for_the_next_look() {
    // The bus does not know the free member, so its chat is refused: the share is not given, and the holder is not told
    // that it was.
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus_with(&owner, &[("inv-1", 1), ("claude-1", 2)]).await;

    look(&mut owner).await;
    look(&mut owner).await;
    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Waiting { .. })),
        "a share whose chat is refused stays waiting"
    );
    assert!(
        !chats(&daemon)
            .iter()
            .any(|(to, text)| to == "claude-1" && text.contains("1.1#1")),
        "the holder is not told of a share that was not given"
    );
}

#[tokio::test]
async fn a_share_given_to_a_failed_member_goes_back_to_waiting() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
    look(&mut owner).await;
    let (_role, mut found) = owner.parts.state.find_task_mut(&task(3)).unwrap();
    found.transition(TaskStatus::Running).unwrap();
    found.transition(TaskStatus::Failed).unwrap();

    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Waiting { .. })),
        "the share of a failed member waits again"
    );
}

#[tokio::test]
async fn every_step_of_the_look_marks_the_state_as_changed() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    let mut look = Look::default();

    owner
        .look_at_shares(&team_id(0), &mut look)
        .await
        .expect("the look at the shares is decided");

    assert!(
        look.changed,
        "opening the shares changes the state, and the look must save it"
    );
}

#[tokio::test]
async fn a_member_given_an_item_takes_no_share_at_the_same_look() {
    // A member that holds an item is not free for a share. The looks are the team's own look (`look_after`). This test
    // gives no member a new item during the look, so it does not observe the order of the item assignment and the share
    // step: `a_free_member_given_an_item_by_the_look_takes_no_share_at_that_look` pins that order.
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    work_on(&mut state, "1.2", "claude-2");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    team_look(&mut owner).await;
    team_look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Waiting { .. })),
        "the member that holds an item takes no share"
    );
}

#[tokio::test]
async fn a_free_member_given_an_item_by_the_look_takes_no_share_at_that_look() {
    // Item 2.1 is ready (feature 2 depends on nothing) and claude-2 is free, so the item assignment of the look gives 2.1
    // to claude-2. The share 1.1#1 waits for a free member: if the share step ran before the assignment, claude-2 would
    // take it at the same look. Items of one feature run in order, so the ready item is in another feature than 1.1.
    const LIST_WITH_TWO_FEATURES: &str = "\
Two features; feature 2 does not wait for feature 1.
1. Work
[ ] 1.1 Rewrite the merge step
    Do it.
    Expected result:
    - about 300 lines
    Checks:
    - run it
    Share: check every claim of this item
    Share: write the rig tests
2. Other work
Depends on: none
[ ] 2.1 Another item
    Do it.
    Expected result:
    - it works
    Checks:
    - run it
";
    let mut state = team_state_with_list(LIST_WITH_TWO_FEATURES);
    work_on(&mut state, "1.1", "claude-1");
    // The shares are open before the look, so they wait for a free member during it.
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_shares("1.1".parse::<ItemId>().unwrap(), at(0))
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    // The assignment switches the free member's worktree to the item's branch, so the worktree is a git repository
    // with the base branch `main`.
    let worktree = daemon.home.worktree_dir(&repo(), &task(3));
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "-q", "-b", "main"]);
    git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Base"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    team_look(&mut owner).await;

    let item = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("2.1".parse::<ItemId>().unwrap())
        .unwrap();
    assert!(
        matches!(item.phase(), ItemPhase::InProgress { assignee, .. } if assignee.as_str() == "claude-2"),
        "the look gives the ready item to the free member"
    );
    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Waiting { .. })),
        "the member given an item at this look takes no share at the same look"
    );
    assert!(
        chats(&daemon).iter().all(|(to, _)| to != "claude-2"),
        "claude-2 is sent no share chat at this look"
    );
}

#[tokio::test]
async fn a_waiting_share_is_dropped_when_its_item_goes_to_review() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_shares("1.1".parse::<ItemId>().unwrap(), at(0))
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse::<ItemId>().unwrap(),
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![],
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Dropped { .. })),
        "a waiting share of an item in review is dropped"
    );
    assert!(
        matches!(share(&owner, "1.1#2"), Some(ShareState::Dropped { .. })),
        "every waiting share of the item is dropped"
    );
}

#[tokio::test]
async fn a_share_of_an_item_that_left_progress_is_returned_without_an_error() {
    // The item goes to review while its share is given and unanswered: the share is returned to nobody, and the team
    // look goes on, at this look and at the next ones.
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
    look(&mut owner).await;
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse::<ItemId>().unwrap(),
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![],
            },
        )
        .unwrap();

    daemon.clock.advance(time::Duration::minutes(61));
    look(&mut owner).await;
    daemon.clock.advance(time::Duration::minutes(60));
    look(&mut owner).await;

    assert!(
        matches!(
            share(&owner, "1.1#1"),
            Some(ShareState::Returned {
                why: ReturnReason::NotAnswered,
                ..
            })
        ),
        "the given share is returned after two periods, though its item has no holder"
    );
    assert!(
        matches!(share(&owner, "1.1#2"), Some(ShareState::Dropped { .. })),
        "the waiting share of the item in review is dropped"
    );
}

/// Reporter for the history of the helper below: a problem of the history is not part of what it checks.
#[derive(Debug)]
struct QuietReporter;

impl Reporter for QuietReporter {
    fn report(&self, _problem: &Problem) {}
}

/// The scenario of the first two tests of this file, up to the holder's share being returned after two periods: the
/// share is given, reminded and returned.
async fn given_reminded_and_returned() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
    look(&mut owner).await;
    daemon.clock.advance(time::Duration::minutes(61));
    look(&mut owner).await;
    daemon.clock.advance(time::Duration::minutes(60));
    look(&mut owner).await;
}

/// The scenario of the last test of this file: a waiting share is dropped when its item goes to review.
async fn dropped_when_in_review() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_shares("1.1".parse::<ItemId>().unwrap(), at(0))
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse::<ItemId>().unwrap(),
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![],
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
}

/// Plays the scenarios of this file with a history layer, reads the daemon's log back and checks that the four share
/// events are in it with their levels; records them in `observed` for the coverage test of every log event.
pub(super) async fn record_share_events(observed: &mut BTreeSet<LogEvent>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(QuietReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(crate::testing::ManualClock::new(at(0))),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    Box::pin(async {
        given_reminded_and_returned().await;
        dropped_when_in_review().await;
    })
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    for (event, level) in [
        (LogEvent::ShareGiven, LogLevel::Info),
        (LogEvent::ShareReminded, LogLevel::Info),
        (LogEvent::ShareReturned, LogLevel::Warn),
        (LogEvent::ShareDropped, LogLevel::Info),
    ] {
        let found = logs.iter().find(|entry| entry.event() == event);
        let found = found.unwrap_or_else(|| panic!("the daemon log has no {event} record"));
        assert_eq!(found.level(), level, "{event}");
        observed.insert(event);
    }
}

/// Gives share `1.1#1` of item 1.1, which `claude-1` holds, to `claude-2` in its task, as the look does.
fn given_1_1_1_to_claude_2(state: &mut State) {
    let mut team = state.team_mut(&team_id(0)).unwrap();
    team.open_shares("1.1".parse::<ItemId>().unwrap(), at(0)).unwrap();
    team.give_share("1.1#1".parse().unwrap(), "claude-2".parse().unwrap(), task(3), at(0))
        .unwrap();
}

/// Writes `name` in the task directory of `task`, as the member writes its answer of a share.
fn write_answer(owner: &Owner, task: &TaskId, name: &str, text: &str) {
    let dir = owner.parts.store.home().task_dir(task);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
}

/// The run of `task` ends with `message`: the daemon settles it as it does after a run.
fn member_run_ends(owner: &mut Owner, task: &TaskId, message: &str) {
    let located = owner.locate(task).expect("the task is located");
    owner
        .after_run(
            task,
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Sleeping,
            },
            Some(message),
        )
        .expect("the run is settled");
}

#[tokio::test]
async fn a_shares_answer_is_passed_to_the_holder_with_its_text() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    given_1_1_1_to_claude_2(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    write_answer(&owner, &task(3), "share-1.1-1.md", "Every claim holds.\n");

    member_run_ends(&mut owner, &task(3), "Answered.\nSHARE: 1.1#1\nSTATUS: SLEEPING");
    owner.flush_outbox().await.unwrap();

    let told: Vec<_> = chats(&daemon).into_iter().filter(|(to, _)| to == "claude-1").collect();
    assert_eq!(told.len(), 1, "the holder is told the answer once: {told:?}");
    assert!(
        told[0].1.contains("Every claim holds.") && told[0].1.contains("share-1.1-1.md"),
        "the answer comes with its text and its file: {told:?}"
    );
    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Answered { by, .. }) if by.as_str() == "claude-2"),
        "the answer is recorded as given by the member"
    );
}

#[tokio::test]
async fn an_answer_line_without_its_file_is_told_to_the_member_once() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    given_1_1_1_to_claude_2(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    member_run_ends(&mut owner, &task(3), "SHARE: 1.1#1\nSTATUS: SLEEPING");
    owner.flush_outbox().await.unwrap();
    member_run_ends(&mut owner, &task(3), "SHARE: 1.1#1\nSTATUS: SLEEPING");
    owner.flush_outbox().await.unwrap();

    let told: Vec<_> = chats(&daemon)
        .into_iter()
        .filter(|(to, text)| to == "claude-2" && text.contains("share-1.1-1.md"))
        .collect();
    assert_eq!(told.len(), 1, "the member is asked for the file once: {told:?}");
    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Given { .. })),
        "the share stays given until its file has text"
    );
}

#[tokio::test]
async fn an_answer_after_the_item_went_to_review_still_reaches_the_holder() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    given_1_1_1_to_claude_2(&mut state);
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse::<ItemId>().unwrap(),
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![],
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    write_answer(&owner, &task(3), "share-1.1-1.md", "Late, but here.\n");

    member_run_ends(&mut owner, &task(3), "SHARE: 1.1#1\nSTATUS: SLEEPING");
    owner.flush_outbox().await.unwrap();

    let told: Vec<_> = chats(&daemon).into_iter().filter(|(to, _)| to == "inv-1").collect();
    assert_eq!(
        told.len(),
        1,
        "the coordinator takes the answer when no member holds the item: {told:?}"
    );
    assert!(told[0].1.contains("Late, but here."), "{told:?}");
    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Answered { .. })),
        "the answer is recorded"
    );
}

#[tokio::test]
async fn an_answer_for_a_share_given_to_another_member_is_ignored() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    given_1_1_1_to_claude_2(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    write_answer(&owner, &task(2), "share-1.1-1.md", "Not mine to answer.\n");

    member_run_ends(&mut owner, &task(2), "SHARE: 1.1#1\nSTATUS: SLEEPING");
    owner.flush_outbox().await.unwrap();

    assert!(
        chats(&daemon)
            .iter()
            .all(|(_, text)| !text.contains("Not mine to answer.")),
        "the holder's answer for another member's share is passed to nobody"
    );
    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
        "the share stays given to its member"
    );
    write_answer(&owner, &task(3), "share-1.1-1.md", "The member's own answer.\n");
    member_run_ends(&mut owner, &task(3), "SHARE: 1.1#1\nSTATUS: SLEEPING");
    owner.flush_outbox().await.unwrap();
    assert!(
        chats(&daemon)
            .iter()
            .any(|(to, text)| to == "claude-1" && text.contains("The member's own answer.")),
        "the member's answer still reaches the holder after the ignored one"
    );
}

#[tokio::test]
async fn an_owed_answer_is_sent_to_the_bus_when_the_owner_queues_it_at_recovery() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    given_1_1_1_to_claude_2(&mut state);
    state
        .team_mut(&team_id(0))
        .unwrap()
        .owe_share_answer(
            "1.1#1".parse().unwrap(),
            "claude-1".parse().unwrap(),
            "the owed text".to_owned(),
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    owner.queue_owed_share_answers().await.unwrap();
    owner.flush_outbox().await.unwrap();

    let told: Vec<_> = chats(&daemon).into_iter().filter(|(to, _)| to == "claude-1").collect();
    assert_eq!(told.len(), 1, "the owed answer is sent once: {told:?}");
    assert!(told[0].1.contains("the owed text"), "{told:?}");
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    assert!(team.owed_share_answers().is_empty(), "the bus took the answer");
}
