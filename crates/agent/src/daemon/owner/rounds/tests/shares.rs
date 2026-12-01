//! The shares of a team's items, given out, reminded and returned by the team look. A coordinator (task 1, `inv-1`), a
//! member that holds item 1.1 (task 2, `claude-1`) and a free member (task 3, `claude-2`) work through the real
//! `agentbus`; the tests move the clock of the daemon, never the wall clock.

use agent_core::ids::ItemId;
use agent_core::state::{Crew, ItemPhase, MergeMode, ReturnReason, ShareState, State, TaskListText, Team, TeamMembers};
use agent_core::task_list::ShareId;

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
    let members = [("inv-1", 1), ("claude-1", 2), ("claude-2", 3)];
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("inv-1".parse().unwrap()),
            members: members
                .into_iter()
                .map(|(name, n)| {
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
async fn a_member_given_an_item_takes_no_share_at_the_same_look() {
    // The team look gives out items before shares, so a member that holds an item is not free for a share; this look
    // sees the member already holding item 1.2, as the item assignment leaves it.
    let mut state = team_state();
    work_on(&mut state, "1.1", "claude-1");
    work_on(&mut state, "1.2", "claude-2");
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;

    look(&mut owner).await;
    look(&mut owner).await;

    assert!(
        matches!(share(&owner, "1.1#1"), Some(ShareState::Waiting { .. })),
        "the member that holds an item takes no share"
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
