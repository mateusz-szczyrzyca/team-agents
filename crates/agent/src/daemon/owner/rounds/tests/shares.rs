//! The shares of a team's items, given out, reminded and returned by the team look. A coordinator (task 1, `inv-1`), a
//! member that holds item 1.1 (task 2, `claude-1`) and a free member (task 3, `claude-2`) work through the real
//! `agentbus`; the tests move the clock of the daemon, never the wall clock.

use std::collections::BTreeSet;
use std::sync::Arc;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::ids::{ItemId, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{Crew, ItemPhase, MergeMode, ReturnReason, ShareState, State, TaskListText, Team, TeamMembers};
use agent_core::status::TaskStatus;
use agent_core::task_list::ShareId;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Setup};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::rig::{self as harness, Rig, git};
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
    // A line that does not end with a newline is one agentbus is still appending: it is left for the next read.
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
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
    crate::recorded_worktree::create(&daemon.home, &worktree, "fixture\n");
    git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Base"]);
    daemon.attach_origin(&worktree);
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
    record_answer_events(observed).await;
}

/// Gives share `1.1#1` of item 1.1, which `claude-1` holds, to `claude-2` in its task, as the look does.
fn given_1_1_1_to_claude_2(state: &mut State) {
    let mut team = state.team_mut(&team_id(0)).unwrap();
    team.open_shares("1.1".parse::<ItemId>().unwrap(), at(0)).unwrap();
    team.give_share("1.1#1".parse().unwrap(), "claude-2".parse().unwrap(), task(3), at(0))
        .unwrap();
}

/// The team of the rig tests of the shares, started: the agents are given in the order of [`TEAM`], and the daemon runs.
async fn started_team(agents: &[harness::Agent]) -> Rig {
    let mut rig = Rig::new(agents, 1, true).await;
    rig.start().await;
    rig
}

/// The agents of the team of the rig tests: the coordinator, the holder of item 1.1 and the member that is given its share.
const TEAM: &[&str] = &["inv-1", "claude-1", "claude-2"];

/// The chats the harness put on the bus of `rig`, as (recipient, text), oldest first.
fn rig_chats(rig: &Rig) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    // A line that does not end with a newline is one agentbus is still appending: it is left for the next read.
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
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

/// The texts of the chats to `to` that contain `needle`, oldest first.
fn chats_to_with(rig: &Rig, to: &str, needle: &str) -> Vec<String> {
    rig_chats(rig)
        .into_iter()
        .filter(|(recipient, text)| recipient == to && text.contains(needle))
        .map(|(_, text)| text)
        .collect()
}

/// The state of share `id` in `state`; `None` when the team records no such share.
fn rig_share(state: &State, id: &str) -> Option<ShareState> {
    let id: ShareId = id.parse().unwrap();
    state
        .teams()
        .first()?
        .shares()
        .iter()
        .find(|record| record.id() == id)
        .map(|record| record.state().clone())
}

/// Writes `text` as the answer file `share-1.1-1.md` of share `1.1#1` in the task directory of `task`, as a member writes it.
fn write_answer_of_1_1_1(rig: &Rig, task: &TaskId, text: &str) {
    let dir = rig.home.task_dir(task);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("share-1.1-1.md"), text).unwrap();
}

/// Lets the second run of `task` go on: its scenario holds until the file `.fake-release-2` exists in its worktree.
fn release_second_run(rig: &Rig, task: &TaskId) {
    std::fs::write(rig.worktree(task).join(".fake-release-2"), "").unwrap();
}

#[tokio::test]
async fn a_shares_answer_is_passed_to_the_holder_with_its_text() {
    let mut rig = started_team(&[
        harness::investigator("inv-1", "sleep"),
        harness::normal("claude-1", "sleep"),
        harness::normal("claude-2", "share-answer:1.1#1"),
        harness::investigator("inv-r1", "sleep"),
        harness::investigator("inv-r2", "sleep"),
    ])
    .await;
    rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    rig.state_where("share 1.1#1 to be answered", |state| {
        matches!(rig_share(state, "1.1#1"), Some(ShareState::Answered { .. }))
    })
    .await;
    rig.wait_for("the holder to be told the answer", || {
        !chats_to_with(&rig, "claude-1", "Answer of 1.1#1.").is_empty()
    })
    .await;
    let told = chats_to_with(&rig, "claude-1", "Answer of 1.1#1.");
    let state = rig.state();
    rig.stop().await.unwrap();

    assert_eq!(told.len(), 1, "the holder is told the answer once: {told:?}");
    assert!(
        told[0].contains("share-1.1-1.md"),
        "the answer comes with its file: {told:?}"
    );
    assert!(
        matches!(rig_share(&state, "1.1#1"), Some(ShareState::Answered { by, .. }) if by.as_str() == "claude-2"),
        "the answer is recorded as given by the member"
    );
}

#[tokio::test]
async fn an_answer_line_without_its_file_is_told_to_the_member_once() {
    let mut rig = started_team(&[
        harness::investigator("inv-1", "sleep"),
        harness::normal("claude-1", "sleep"),
        harness::normal("claude-2", "share-line:1.1#1"),
        harness::investigator("inv-r1", "sleep"),
        harness::investigator("inv-r2", "sleep"),
    ])
    .await;
    let (_, tasks) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let member = tasks[2].clone();
    // The ask is sent when the first run ends, a moment after the test sees the share given: wait for it.
    rig.wait_for("the member to be asked for its file", || {
        !chats_to_with(&rig, "claude-2", "is missing or empty").is_empty()
    })
    .await;
    // The ask wakes the member, so its second run ends with the same line; the daemon must not ask a second time.
    rig.prompt(&member, 2).await;
    rig.status_is(&member, TaskStatus::Waiting).await;
    let asks = chats_to_with(&rig, "claude-2", "is missing or empty");
    let passed = chats_to_with(&rig, "claude-1", "was answered by");
    let state = rig.state();
    rig.stop().await.unwrap();

    assert_eq!(asks.len(), 1, "the member is asked for the file once: {asks:?}");
    assert!(
        passed.is_empty(),
        "the holder is told nothing of a missing file: {passed:?}"
    );
    assert!(
        matches!(rig_share(&state, "1.1#1"), Some(ShareState::Given { .. })),
        "the share stays given until its file has text"
    );
}

#[tokio::test]
async fn an_answer_after_the_item_went_to_review_still_reaches_the_holder() {
    let mut rig = started_team(&[
        harness::investigator("inv-1", "sleep,integrate"),
        // The holder sleeps until the share is given to the member, which wakes it; then it does the item.
        harness::normal("claude-1", "sleep,work"),
        // The member's run is held until the test releases it, after the item went to review.
        harness::normal("claude-2", "sleep,clean-held-done:SHARE: 1.1#1"),
        harness::investigator("inv-r1", "done:VERDICT: APPROVE"),
        harness::investigator("inv-r2", "done:VERDICT: APPROVE"),
    ])
    .await;
    let (_, tasks) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let member = tasks[2].clone();
    rig.state_where(
        "share 1.1#1 to be given to claude-2",
        |state| matches!(rig_share(state, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
    )
    .await;
    rig.item_where("1.1", "to be in review", |phase| {
        matches!(phase, ItemPhase::InReview { .. } | ItemPhase::Done { .. })
    })
    .await;
    write_answer_of_1_1_1(&rig, &member, "Late, but here.\n");
    release_second_run(&rig, &member);
    rig.wait_for("the coordinator to be told the late answer", || {
        !chats_to_with(&rig, "inv-1", "Late, but here.").is_empty()
    })
    .await;
    // The chat goes out before the daemon saves the state that records the answer: the state is waited for, not read at once.
    rig.state_where("share 1.1#1 to be answered", |state| {
        matches!(rig_share(state, "1.1#1"), Some(ShareState::Answered { .. }))
    })
    .await;
    let told = chats_to_with(&rig, "inv-1", "Late, but here.");
    let state = rig.state();
    rig.stop().await.unwrap();

    assert_eq!(
        told.len(),
        1,
        "the coordinator takes the answer when no member holds the item: {told:?}"
    );
    assert!(
        matches!(rig_share(&state, "1.1#1"), Some(ShareState::Answered { .. })),
        "the answer is recorded"
    );
}

#[tokio::test]
async fn an_answer_for_a_share_given_to_another_member_is_ignored() {
    let mut rig = started_team(&[
        harness::investigator("inv-1", "sleep"),
        // The holder sleeps at the start; the share given to the member wakes it, and its second run writes an answer.
        harness::normal("claude-1", "sleep,share-answer:1.1#1"),
        // The member's run is held until the test releases it, after the holder's answer was ignored.
        harness::normal("claude-2", "sleep,clean-held-done:SHARE: 1.1#1"),
        harness::investigator("inv-r1", "sleep"),
        harness::investigator("inv-r2", "sleep"),
    ])
    .await;
    let (_, tasks) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let (holder, member) = (tasks[1].clone(), tasks[2].clone());
    rig.state_where(
        "share 1.1#1 to be given to claude-2",
        |state| matches!(rig_share(state, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
    )
    .await;
    write_answer_of_1_1_1(&rig, &member, "The member's own answer.\n");
    release_second_run(&rig, &member);
    rig.wait_for("the holder to be told the member's answer", || {
        !chats_to_with(&rig, "claude-1", "The member's own answer.").is_empty()
    })
    .await;
    rig.prompt(&holder, 2).await;
    rig.status_is(&holder, TaskStatus::Waiting).await;
    // The chat goes out before the daemon saves the state that records the answer: the state is waited for, not read at once.
    rig.state_where("share 1.1#1 to be answered", |state| {
        matches!(rig_share(state, "1.1#1"), Some(ShareState::Answered { .. }))
    })
    .await;
    let passed: Vec<_> = rig_chats(&rig)
        .into_iter()
        .filter(|(_, text)| text.contains("Answer of 1.1#1."))
        .collect();
    let state = rig.state();
    assert!(
        passed.is_empty(),
        "the holder's answer for another member's share is passed to nobody: {passed:?}"
    );
    assert!(
        matches!(rig_share(&state, "1.1#1"), Some(ShareState::Answered { by, .. }) if by.as_str() == "claude-2"),
        "the member's own answer is the one recorded"
    );

    let told = chats_to_with(&rig, "claude-1", "The member's own answer.");
    rig.stop().await.unwrap();
    assert_eq!(
        told.len(),
        1,
        "the member's answer still reaches the holder after the ignored one: {told:?}"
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

    owner.queue_owed_share_answers();
    owner.flush_outbox().await.unwrap();

    let told: Vec<_> = chats(&daemon).into_iter().filter(|(to, _)| to == "claude-1").collect();
    assert_eq!(told.len(), 1, "the owed answer is sent once: {told:?}");
    assert!(told[0].1.contains("the owed text"), "{told:?}");
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    assert!(team.owed_share_answers().is_empty(), "the bus took the answer");
}

#[tokio::test]
async fn an_owed_answer_is_sent_by_the_first_team_look_after_a_restart() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    given_1_1_1_to_claude_2(&mut state);
    state
        .team_mut(&team_id(0))
        .unwrap()
        .owe_share_answer(
            "1.1#1".parse().unwrap(),
            "claude-1".parse().unwrap(),
            "the owed text after a restart".to_owned(),
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    owner.team_life().await.unwrap();

    let told: Vec<_> = chats(&daemon).into_iter().filter(|(to, _)| to == "claude-1").collect();
    assert_eq!(
        told.len(),
        1,
        "the first look after the restart sends the owed answer once: {told:?}"
    );
    assert!(told[0].1.contains("the owed text after a restart"), "{told:?}");
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    assert!(team.owed_share_answers().is_empty(), "the bus took the answer");
}

/// Runs a team in which the member of share `1.1#1` ends its run with the line `SHARE: 1.1#1` while the test holds it. The
/// test writes `file` as the answer file of the share, or makes the answer path a directory when `file` is `None`, and
/// releases the run. Returns the rig and the member's task.
async fn team_whose_member_answers_with(file: Option<Vec<u8>>) -> (Rig, TaskId) {
    let rig = started_team(&[
        harness::investigator("inv-1", "sleep"),
        harness::normal("claude-1", "sleep"),
        harness::normal("claude-2", "sleep,clean-held-done:SHARE: 1.1#1"),
        harness::investigator("inv-r1", "sleep"),
        harness::investigator("inv-r2", "sleep"),
    ])
    .await;
    let (_, tasks) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let member = tasks[2].clone();
    rig.state_where(
        "share 1.1#1 to be given to claude-2",
        |state| matches!(rig_share(state, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
    )
    .await;
    let dir = rig.home.task_dir(&member);
    let path = dir.join("share-1.1-1.md");
    match file {
        Some(bytes) => {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
        None => std::fs::create_dir_all(&path).unwrap(),
    }
    release_second_run(&rig, &member);
    (rig, member)
}

/// Checks that an answer file which cannot be passed on makes its member asked for the file once, and that the holder
/// is told nothing and the share stays given.
async fn answer_file_is_asked_again(file: Option<Vec<u8>>) {
    let (mut rig, _) = team_whose_member_answers_with(file).await;
    rig.wait_for("the member to be asked for its file", || {
        !chats_to_with(&rig, "claude-2", "is missing or empty").is_empty()
    })
    .await;
    let asks = chats_to_with(&rig, "claude-2", "is missing or empty");
    let passed = chats_to_with(&rig, "claude-1", "was answered by");
    let state = rig.state();
    rig.stop().await.unwrap();

    assert_eq!(asks.len(), 1, "the member is asked for the file once: {asks:?}");
    assert!(passed.is_empty(), "the holder is told nothing of this file: {passed:?}");
    assert!(
        matches!(rig_share(&state, "1.1#1"), Some(ShareState::Given { .. })),
        "the share stays given until its file can be read"
    );
}

#[tokio::test]
async fn an_empty_answer_file_is_asked_again_and_the_share_stays_given() {
    answer_file_is_asked_again(Some(Vec::new())).await;
}

#[tokio::test]
async fn a_whitespace_only_answer_file_is_asked_again_and_the_share_stays_given() {
    answer_file_is_asked_again(Some(b" \n\t\r\n  ".to_vec())).await;
}

#[tokio::test]
async fn an_answer_file_over_the_byte_limit_is_asked_again_and_the_share_stays_given() {
    answer_file_is_asked_again(Some(vec![b'x'; agent_core::questions::MAX_QUESTIONS_BYTES + 1])).await;
}

/// 96 KiB, the longest answer file of a share: the bus takes the answer as one command argument, and Linux refuses one
/// over 128 KiB (question 2 of the shares task).
const SHARE_ANSWER_LIMIT: usize = 96 * 1024;

#[tokio::test]
async fn an_answer_file_one_byte_over_the_share_limit_is_asked_again_and_the_share_stays_given() {
    answer_file_is_asked_again(Some(vec![b'x'; SHARE_ANSWER_LIMIT + 1])).await;
}

#[tokio::test]
async fn an_answer_file_of_exactly_the_share_limit_is_passed_to_the_holder() {
    let mut text = b"Answer of 1.1#1.\n".to_vec();
    text.resize(SHARE_ANSWER_LIMIT, b'x');
    let (mut rig, _) = team_whose_member_answers_with(Some(text)).await;
    rig.wait_for("the holder to be told the answer", || {
        !chats_to_with(&rig, "claude-1", "was answered by").is_empty()
    })
    .await;
    let passed = chats_to_with(&rig, "claude-1", "was answered by");
    let asks = chats_to_with(&rig, "claude-2", "is missing or empty");
    rig.stop().await.unwrap();

    assert_eq!(
        passed.len(),
        1,
        "the holder is told the answer of the limit once: {passed:?}"
    );
    assert!(asks.is_empty(), "a file of the limit is not asked again: {asks:?}");
}

#[tokio::test]
async fn an_answer_file_that_is_not_utf8_is_asked_again_and_the_share_stays_given() {
    answer_file_is_asked_again(Some(vec![b'o', b'k', 0xff, 0xfe])).await;
}

#[tokio::test]
async fn an_answer_path_that_cannot_be_read_as_a_file_is_asked_again() {
    answer_file_is_asked_again(None).await;
}

/// The agents of a second team of the rig, with names no other team has: the coordinator, the holder of item 1.1 and the
/// member that is given its share.
const SECOND_TEAM: &[&str] = &["inv-2", "claude-3", "claude-4"];

/// The team whose coordinator is `coordinator`, in `state`.
fn team_of<'a>(state: &'a State, coordinator: &str) -> Option<&'a Team> {
    state.teams().iter().find(|team| {
        team.crew()
            .coordinator()
            .is_some_and(|found| found.agent().name() == coordinator)
    })
}

/// The state of share `id` in the team whose coordinator is `coordinator`; `None` when there is no such team or share.
fn share_of_team(state: &State, coordinator: &str, id: &str) -> Option<ShareState> {
    let id: ShareId = id.parse().unwrap();
    team_of(state, coordinator)?
        .shares()
        .iter()
        .find(|record| record.id() == id)
        .map(|record| record.state().clone())
}

#[tokio::test]
async fn a_missing_answer_file_is_noticed_once_in_each_team() {
    let mut rig = started_team(&[
        harness::investigator("inv-1", "sleep"),
        harness::normal("claude-1", "sleep"),
        harness::normal("claude-2", "sleep,clean-held-done:SHARE: 1.1#1"),
        harness::investigator("inv-r1", "sleep"),
        harness::investigator("inv-r2", "sleep"),
        harness::investigator("inv-2", "sleep"),
        harness::normal("claude-3", "sleep"),
        harness::normal("claude-4", "sleep,clean-held-done:SHARE: 1.1#1"),
        harness::investigator("inv-r3", "sleep"),
        harness::investigator("inv-r4", "sleep"),
    ])
    .await;
    let (_, tasks_a) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let (_, tasks_b) = rig.run(SECOND_TEAM, LIST, MergeMode::Autopilot, Some("inv-2")).await;
    rig.state_where("share 1.1#1 to be given in both teams", |state| {
        matches!(share_of_team(state, "inv-1", "1.1#1"), Some(ShareState::Given { .. }))
            && matches!(share_of_team(state, "inv-2", "1.1#1"), Some(ShareState::Given { .. }))
    })
    .await;
    // Both members end their runs without a file: the same share id in two teams is asked for in each.
    release_second_run(&rig, &tasks_a[2]);
    release_second_run(&rig, &tasks_b[2]);
    rig.wait_for("both members to be asked for their files", || {
        !chats_to_with(&rig, "claude-2", "is missing or empty").is_empty()
            && !chats_to_with(&rig, "claude-4", "is missing or empty").is_empty()
    })
    .await;
    // The asks are kept in each team's state, so a restart of the daemon does not ask again.
    rig.state_where("both teams to keep their asks in the state", |state| {
        team_of(state, "inv-1").is_some_and(|team| team.share_file_asked("1.1#1".parse().unwrap()))
            && team_of(state, "inv-2").is_some_and(|team| team.share_file_asked("1.1#1".parse().unwrap()))
    })
    .await;
    let asked_a = chats_to_with(&rig, "claude-2", "is missing or empty");
    let asked_b = chats_to_with(&rig, "claude-4", "is missing or empty");
    rig.stop().await.unwrap();

    assert_eq!(asked_a.len(), 1, "team one asks its member once: {asked_a:?}");
    assert_eq!(asked_b.len(), 1, "team two asks its member once: {asked_b:?}");
}

/// The message of the log record of a share answer that names a share not given to any member.
const NOT_GIVEN_REFUSAL: &str = "a share answer is refused: the share is not given to any member";

/// Whether the rig's history holds a `request_refused` with the message `refusal`. A history that cannot be read yet, while
/// the daemon writes it, counts as not yet.
fn refusal_logged(rig: &Rig, refusal: &str) -> bool {
    let Ok(reader) = Reader::open(&rig.home.history_file()) else {
        return false;
    };
    let Ok(logs) = reader.daemon_logs() else {
        return false;
    };
    logs.iter()
        .any(|entry| entry.event() == LogEvent::RequestRefused && entry.message() == refusal)
}

#[tokio::test]
async fn an_answer_for_a_share_that_is_not_given_is_refused_and_logged() {
    let mut rig = started_team(&[
        harness::investigator("inv-1", "sleep"),
        harness::normal("claude-1", "sleep"),
        // The member names share 1.1#2 in its final message: that share waits, and is given to no member.
        harness::normal("claude-2", "sleep,clean-held-done:SHARE: 1.1#2"),
        harness::investigator("inv-r1", "sleep"),
        harness::investigator("inv-r2", "sleep"),
    ])
    .await;
    let (_, tasks) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let member = tasks[2].clone();
    rig.state_where(
        "share 1.1#1 to be given to claude-2",
        |state| matches!(rig_share(state, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
    )
    .await;
    release_second_run(&rig, &member);
    rig.wait_for("the refused share answer to be logged", || {
        refusal_logged(&rig, NOT_GIVEN_REFUSAL)
    })
    .await;
    let state = rig.state();
    let holder_told = chats_to_with(&rig, "claude-1", "was answered by");
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let refused = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::RequestRefused && entry.message() == NOT_GIVEN_REFUSAL)
        .unwrap_or_else(|| panic!("the daemon log has no refused share answer"));
    assert_eq!(
        refused.level(),
        LogLevel::Warn,
        "a refused share answer is logged at warn"
    );
    assert!(
        holder_told.is_empty(),
        "the holder is told nothing of a refused answer: {holder_told:?}"
    );
    assert!(
        matches!(rig_share(&state, "1.1#2"), Some(ShareState::Waiting { .. })),
        "the share that was named stays waiting"
    );
}

/// Runs a member's answer that is passed to the holder, and the holder's line of a share given to another task, with the
/// daemon's log kept in the rig's history, and records `request_refused` in `observed`.
async fn record_answer_events(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            harness::investigator("inv-1", "sleep"),
            harness::normal("claude-1", "sleep,share-line:1.1#1"),
            harness::normal("claude-2", "sleep,clean-held-done:SHARE: 1.1#1"),
            harness::investigator("inv-r1", "sleep"),
            harness::investigator("inv-r2", "sleep"),
        ],
        1,
        true,
    )
    .await;
    rig.start_with_log_layer(HistoryLayer::deferred(
        LogLevel::Debug,
        rig.history_test_clock(),
        Secrets::default(),
    ))
    .await;
    let (_, tasks) = rig.run(TEAM, LIST, MergeMode::Autopilot, Some("inv-1")).await;
    let (holder, member) = (tasks[1].clone(), tasks[2].clone());
    rig.state_where(
        "share 1.1#1 to be given to claude-2",
        |state| matches!(rig_share(state, "1.1#1"), Some(ShareState::Given { to, .. }) if to.as_str() == "claude-2"),
    )
    .await;
    // The holder's line names the share while its member is still held, so the share is given to the member: it is
    // refused as a share given to another task, before the member's answer is written and released.
    rig.wait_for("the refused share answer to be logged", || {
        refusal_logged(&rig, "a share answer is refused: the share is given to another task")
    })
    .await;
    write_answer_of_1_1_1(&rig, &member, "Logged answer.\n");
    release_second_run(&rig, &member);
    rig.wait_for("the holder to be told the answer", || {
        !chats_to_with(&rig, "claude-1", "Logged answer.").is_empty()
    })
    .await;
    rig.prompt(&holder, 2).await;
    rig.status_is(&holder, TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    // A share answer that is not given to its member is refused, as a SPLIT line is: a `request_refused` at `warn`. The
    // answer that is passed on has no log event of its own (the human's verdict on the answer events of shares).
    let refused = logs
        .iter()
        .find(|entry| {
            entry.event() == LogEvent::RequestRefused
                && entry.message() == "a share answer is refused: the share is given to another task"
        })
        .unwrap_or_else(|| panic!("the daemon log has no refused share answer"));
    assert_eq!(
        refused.level(),
        LogLevel::Warn,
        "a refused share answer is logged at warn"
    );
    observed.insert(LogEvent::RequestRefused);
}

/// A team with a closed round and only its share helper queued, so starting it records an outside-round stop.
fn share_team_before_member_stop() -> State {
    use agent_core::state::RoundEnd;

    let mut state = team_state();
    let round: agent_core::ids::RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .open_round(&team_id(0), round.clone(), Some("1.2".parse().unwrap()), at(1))
        .unwrap();
    state.close_round(&round, at(2), RoundEnd::Abandoned).unwrap();
    for number in [1, 2] {
        state
            .find_task_mut(&task(number))
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
    }
    state
}

#[tokio::test]
async fn a_member_stopped_outside_a_round_gets_a_share_and_runs() {
    use agent_core::state::{IdleCause, StopCause};

    let daemon = Daemon::new(&share_team_before_member_stop(), None);
    daemon.scenario(3, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner.start_queued().await.unwrap();
    let stopped = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(stopped.status(), TaskStatus::Stopped);
    assert_eq!(stopped.idle(), Some(IdleCause::Stopped(StopCause::OutsideRound)));
    work_on(&mut owner.parts.state, "1.1", "claude-1");

    let path = daemon.home.root().join("share-resume-log.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(QuietReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    Box::pin(async {
        look(&mut owner).await;
        look(&mut owner).await;
        assert!(matches!(share(&owner, "1.1#1"), Some(ShareState::Given { task: holder, .. }) if holder == task(3)));
        assert_eq!(
            owner.parts.state.find_task(&task(3)).unwrap().member.status(),
            TaskStatus::Queued
        );
        owner.start_queued().await.unwrap();
        daemon.wait_for_init(&task(3), 1).await;
        assert_eq!(
            owner.parts.state.find_task(&task(3)).unwrap().member.status(),
            TaskStatus::Running
        );

        team_look(&mut owner).await;

        assert_eq!(
            owner.parts.state.find_task(&task(3)).unwrap().member.status(),
            TaskStatus::Running
        );
        assert!(matches!(share(&owner, "1.1#1"), Some(ShareState::Given { task: holder, .. }) if holder == task(3)));
        owner.stop_runs().await.unwrap();
    })
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(
        logs.iter()
            .filter(|entry| entry.event() == LogEvent::RunOutsideRound)
            .count(),
        0
    );
}

#[tokio::test]
async fn a_member_stopped_by_the_human_gets_no_share() {
    use crate::daemon::control::Steer;
    use agent_core::protocol::{Client, Reply, Target};
    use agent_core::state::{IdleCause, StopCause};

    let daemon = Daemon::new(&share_team_before_member_stop(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    assert_eq!(
        owner
            .control_request(
                &Client::Cli,
                Steer::Stop,
                &Target::Task(task(3)),
                agent_core::decide::control::DecidedBy::Human
            )
            .await
            .unwrap(),
        Ok(Reply::Applied {
            tasks: vec![task(3)],
            entry: None,
        })
    );
    work_on(&mut owner.parts.state, "1.1", "claude-1");

    look(&mut owner).await;
    look(&mut owner).await;
    owner.start_queued().await.unwrap();

    assert!(matches!(share(&owner, "1.1#1"), Some(ShareState::Waiting { .. })));
    let stopped = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(stopped.status(), TaskStatus::Stopped);
    assert_eq!(stopped.idle(), Some(IdleCause::Stopped(StopCause::Human)));
    assert_eq!(stopped.runs().len(), 0);
}

#[tokio::test]
async fn share_answer_minutes_comes_from_the_repository_rules() {
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.configure("[limits]\nshare_answer_minutes = 60\n");
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(
        daemon.home.rules_dir().join("team-agents.toml"),
        "[limits]\nshare_answer_minutes = 1\n",
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    look(&mut owner).await;
    look(&mut owner).await;

    daemon.clock.advance(time::Duration::minutes(1));
    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Given { reminded: true, .. })),
        "the rules file's one-minute period reminds the holder while the global sixty do not"
    );
}
