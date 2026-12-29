//! The publications of a team in the per-item mode: each item is looked at on its own and is published from its holder's
//! branch, and the integration mode keeps the publications it made before.

use std::num::NonZeroU32;

use agent_core::config::PublicationMode;
use agent_core::ids::{BranchName, ItemId, RoundId};
use agent_core::state::{
    Crew, ItemPhase, MergeMode, NewRun, PrNumber, PullRequest, RunEnd, TaskListText, Team, TeamMembers, Timestamp,
};
use agent_core::status::{RunOutcome, TaskStatus};

use super::wants_part_head;
use super::{Joining, Publication, Publish, plan_publications, publisher_of_pr};
use crate::fixtures::{LIST, at, investigator, member, normal, repo, run, task, team_id};

/// Two features that do not wait for each other, with one item each.
const PARALLEL: &str = "\
Build the things.

1. First
[ ] 1.1 One
    Do one.

2. Second
[ ] 2.1 Two
    Do two.
";

/// A team on `list` led by the coordinator `inv-opus` (task 1) with the members `claude-1` (task 2) and `claude-2`
/// (task 3), in the publication mode `mode`.
fn team_on(list: &str, mode: PublicationMode) -> Team {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list.to_owned()).unwrap(),
        crew,
    );
    team.record_publication(mode);
    team
}

/// A per-item team on `list`.
fn per_item(list: &str) -> Team {
    team_on(list, PublicationMode::PerItem)
}

/// An integration team on `list`.
fn integration(list: &str) -> Team {
    team_on(list, PublicationMode::Integration)
}

fn item(text: &str) -> ItemId {
    text.parse().unwrap()
}

fn branch(text: &str) -> BranchName {
    text.parse().unwrap()
}

fn pr(number: u32, head: &str) -> PullRequest {
    PullRequest {
        number: PrNumber::new(NonZeroU32::new(number).unwrap()),
        branch: branch(head),
        opened_at: at(100),
    }
}

fn joining(id: &str, on: &str) -> Joining {
    Joining {
        item: item(id),
        branch: branch(on),
    }
}

/// Moves the task `n` through `statuses`.
fn go(team: &mut Team, n: u32, statuses: &[TaskStatus]) {
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    for status in statuses {
        found.transition(*status).unwrap();
    }
}

/// Gives `id` to `assignee`, on `on`.
fn start(team: &mut Team, id: &str, assignee: &str, on: &str) {
    team.item_mut(item(id))
        .unwrap()
        .advance(ItemPhase::InProgress {
            assignee: assignee.parse().unwrap(),
            branch: branch(on),
        })
        .unwrap();
}

/// Puts `id`, which is in progress, in review on `number`, with its head `head`.
fn review(team: &mut Team, id: &str, number: u32, head: &str) {
    team.item_mut(item(id))
        .unwrap()
        .advance(ItemPhase::InReview {
            pr: pr(number, head),
            reviews: Vec::new(),
        })
        .unwrap();
}

/// Sends `id`, which is in review with a request for changes, to `assignee` on `on`.
fn fix(team: &mut Team, id: &str, assignee: &str, on: &str, number: u32, head: &str) {
    use agent_core::state::{Review, ReviewOutcome};
    use agent_core::status::ReviewVerdict;
    let mut found = team.item_mut(item(id)).unwrap();
    let asked = ["inv-codex", "inv-gemini"]
        .iter()
        .zip([20, 21])
        .map(|(who, n)| Review {
            reviewer: who.parse().unwrap(),
            task: task(n),
            requested_at: at(101),
            outcome: ReviewOutcome::Pending,
        })
        .collect();
    found.ask_reviews(asked).unwrap();
    found
        .submit_review(&task(20), ReviewVerdict::RequestChanges, at(102))
        .unwrap();
    found
        .advance(ItemPhase::Fixing {
            assignee: assignee.parse().unwrap(),
            branch: branch(on),
            pr: pr(number, head),
        })
        .unwrap();
}

/// Task `n` ran from `began` on, ended with `STATUS: DONE`, and waits.
fn reports_done(team: &mut Team, n: u32, began: Timestamp) {
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    found.transition(TaskStatus::Running).unwrap();
    found.begin_run(run(n), began, None).unwrap();
    found
        .end_run(
            at(300),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    found.transition(TaskStatus::Waiting).unwrap();
}

/// Task `n` waits, its last run ended without a report.
fn waits(team: &mut Team, n: u32) {
    go(team, n, &[TaskStatus::Running, TaskStatus::Waiting]);
}

#[test]
fn each_finished_item_opens_its_own_pull_request_while_the_coordinator_still_works() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    reports_done(&mut team, 2, at(10));
    reports_done(&mut team, 3, at(10));
    go(&mut team, 1, &[TaskStatus::Running]);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [
            Publication {
                head_branch: branch("agents/claude-1/task-2-1.1"),
                publisher: task(2),
                publish: Publish::Open {
                    items: vec![joining("1.1", "agents/claude-1/task-2-1.1")]
                },
            },
            Publication {
                head_branch: branch("agents/claude-2/task-3-2.1"),
                publisher: task(3),
                publish: Publish::Open {
                    items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
                },
            },
        ]
    );
}

#[test]
fn a_member_that_is_still_working_publishes_nothing_for_its_item() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    go(&mut team, 2, &[TaskStatus::Running]);
    reports_done(&mut team, 3, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-2/task-3-2.1"),
            publisher: task(3),
            publish: Publish::Open {
                items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
            },
        }]
    );
}

#[test]
fn a_member_that_waits_without_a_done_report_publishes_nothing() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    waits(&mut team, 2);
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn an_item_in_review_does_not_hold_back_a_finished_item() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    review(&mut team, "1.1", 7, "agents/claude-1/task-2-1.1");
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    reports_done(&mut team, 3, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-2/task-3-2.1"),
            publisher: task(3),
            publish: Publish::Open {
                items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
            },
        }]
    );
}

#[test]
fn a_fix_pass_that_is_over_updates_its_own_pull_request_and_joins_nothing() {
    let mut team = per_item(PARALLEL);
    let head = "agents/claude-1/task-2-1.1";
    start(&mut team, "1.1", "claude-1", head);
    review(&mut team, "1.1", 7, head);
    fix(&mut team, "1.1", "claude-1", head, 7, head);
    reports_done(&mut team, 2, at(200));
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    reports_done(&mut team, 3, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [
            Publication {
                head_branch: branch(head),
                publisher: task(2),
                publish: Publish::Update {
                    pr: pr(7, head),
                    fixing: vec![item("1.1")],
                    joining: Vec::new(),
                },
            },
            Publication {
                head_branch: branch("agents/claude-2/task-3-2.1"),
                publisher: task(3),
                publish: Publish::Open {
                    items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
                },
            },
        ]
    );
}

#[test]
fn a_fix_pass_whose_member_is_still_working_publishes_nothing() {
    let mut team = per_item(LIST);
    let head = "agents/claude-1/task-2-1.1";
    start(&mut team, "1.1", "claude-1", head);
    review(&mut team, "1.1", 7, head);
    fix(&mut team, "1.1", "claude-1", head, 7, head);
    go(&mut team, 2, &[TaskStatus::Running]);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_split_part_is_published_from_the_branch_of_its_member() {
    let mut team = per_item(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-b");
    reports_done(&mut team, 2, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-1/task-2-b"),
            publisher: task(2),
            publish: Publish::Open {
                items: vec![joining("1.1", "agents/claude-1/task-2-b")]
            },
        }]
    );
}

#[test]
fn the_publisher_of_a_per_item_pull_request_is_the_task_named_in_its_branch() {
    let team = per_item(LIST);
    let head = format!("agents/claude-1/{}-1.1", task(2));
    let part = format!("agents/claude-1/{}-b", task(2));

    assert_eq!(publisher_of_pr(&team, &pr(7, &head)), Some(task(2)));
    assert_eq!(publisher_of_pr(&team, &pr(7, &part)), Some(task(2)));
}

#[test]
fn a_per_item_pull_request_whose_task_is_not_in_the_crew_has_no_publisher() {
    let team = per_item(LIST);
    let stranger = format!("agents/claude-9/{}-1.1", task(9));
    // The task of the crew is `task(2)` and the one named here only starts with it: it is another task.
    let longer = format!("agents/claude-1/{}0-1.1", task(2));

    assert_eq!(publisher_of_pr(&team, &pr(7, &stranger)), None);
    assert_eq!(publisher_of_pr(&team, &pr(7, &longer)), None);
}

#[test]
fn an_integration_team_opens_one_pull_request_of_the_coordinators_branch_for_two_finished_members() {
    let mut team = integration(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    waits(&mut team, 2);
    waits(&mut team, 3);
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch(&format!("agents/inv-opus/{}", task(1))),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![
                    joining("1.1", "agents/claude-1/task-2-1.1"),
                    joining("2.1", "agents/claude-2/task-3-2.1"),
                ]
            },
        }]
    );
}

#[test]
fn an_integration_team_opens_the_finished_item_on_the_coordinators_branch_while_the_other_is_in_review() {
    let mut team = integration(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    review(&mut team, "1.1", 7, "agents/claude-1/task-2-1.1");
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    waits(&mut team, 3);
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch(&format!("agents/inv-opus/{}", task(1))),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
            },
        }]
    );
}

#[test]
fn an_integration_team_updates_the_pull_request_of_a_fix_pass_and_the_finished_item_opens_on_the_coordinators_branch() {
    let mut team = integration(PARALLEL);
    let head = "agents/claude-1/task-2-1.1";
    start(&mut team, "1.1", "claude-1", head);
    review(&mut team, "1.1", 7, head);
    fix(&mut team, "1.1", "claude-1", head, 7, head);
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    waits(&mut team, 3);
    waits(&mut team, 2);
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [
            Publication {
                head_branch: branch(head),
                publisher: task(1),
                publish: Publish::Update {
                    pr: pr(7, head),
                    fixing: vec![item("1.1")],
                    joining: Vec::new(),
                },
            },
            Publication {
                head_branch: branch(&format!("agents/inv-opus/{}", task(1))),
                publisher: task(1),
                publish: Publish::Open {
                    items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
                },
            },
        ]
    );
}

/// Takes `id`, which is in review, through two approving reviews to the approved phase.
fn approved(team: &mut Team, id: &str) {
    use agent_core::state::{Review, ReviewOutcome};
    use agent_core::status::ReviewVerdict;
    let asked = [("inv-codex", 20), ("inv-gemini", 21)]
        .iter()
        .map(|(who, n)| Review {
            reviewer: who.parse().unwrap(),
            task: task(*n),
            requested_at: at(101),
            outcome: ReviewOutcome::Pending,
        })
        .collect();
    let mut found = team.item_mut(item(id)).unwrap();
    found.ask_reviews(asked).unwrap();
    found.submit_review(&task(20), ReviewVerdict::Approve, at(102)).unwrap();
    found.submit_review(&task(21), ReviewVerdict::Approve, at(103)).unwrap();
    let ItemPhase::InReview { pr, reviews } = found.phase().clone() else {
        panic!("the item is not in review");
    };
    found.advance(ItemPhase::Approved { pr, reviews }).unwrap();
}

#[test]
fn an_approved_item_publishes_nothing_while_another_item_is_finished() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    review(&mut team, "1.1", 7, "agents/claude-1/task-2-1.1");
    approved(&mut team, "1.1");
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    reports_done(&mut team, 3, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-2/task-3-2.1"),
            publisher: task(3),
            publish: Publish::Open {
                items: vec![joining("2.1", "agents/claude-2/task-3-2.1")]
            },
        }]
    );
}

#[test]
fn a_stopped_holder_publishes_its_item_when_the_coordinator_reported_done() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    go(&mut team, 2, &[TaskStatus::Running, TaskStatus::Stopped]);
    reports_done(&mut team, 1, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-1/task-2-1.1"),
            publisher: task(2),
            publish: Publish::Open {
                items: vec![joining("1.1", "agents/claude-1/task-2-1.1")]
            },
        }]
    );
}

#[test]
fn a_stopped_holder_publishes_nothing_while_the_coordinator_has_not_reported_done() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    go(&mut team, 2, &[TaskStatus::Running, TaskStatus::Stopped]);
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn an_item_whose_holder_left_the_crew_is_published_by_the_coordinator_that_reported_done() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-9", "agents/claude-9/task-9-1.1");
    reports_done(&mut team, 1, at(10));

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-9/task-9-1.1"),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("1.1", "agents/claude-9/task-9-1.1")]
            },
        }]
    );
}

#[test]
fn an_item_whose_holder_left_the_crew_waits_while_the_coordinator_has_not_reported_done() {
    let mut team = per_item(PARALLEL);
    start(&mut team, "1.1", "claude-9", "agents/claude-9/task-9-1.1");
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

/// A team in `mode` whose item 2.1 is a returned delivery: its first delivery on the pull request 7 was closed.
fn with_returned_delivery(mode: PublicationMode) -> Team {
    let mut team = team_on(PARALLEL, mode);
    let first = "round-20261111-153001-q1w2".parse().unwrap();
    let second = "round-20261111-153002-q1w2".parse().unwrap();
    team.open_round(first, Some(item("1.1")), at(0)).unwrap();
    team.open_round(second, Some(item("2.1")), at(0)).unwrap();
    start(&mut team, "1.1", "claude-1", "first-work");
    start(&mut team, "2.1", "claude-2", "returned-work");
    review(&mut team, "1.1", 7, "first-work");
    let waiting = team.round_of(item("2.1")).unwrap().id().clone();
    team.deliver_round(&waiting, pr(7, "first-work").number).unwrap();
    team.end_delivery(&waiting, at(20)).unwrap();
    team
}

#[test]
fn a_returned_delivery_of_an_integration_team_is_published_from_a_part_head() {
    let team = with_returned_delivery(PublicationMode::Integration);

    assert!(wants_part_head(&team, item("2.1")));
}

#[test]
fn a_returned_delivery_of_a_per_item_team_is_published_from_its_own_branch() {
    let team = with_returned_delivery(PublicationMode::PerItem);

    assert!(!wants_part_head(&team, item("2.1")));
}

/// Task `n` ran for `round` from `began` and ended its run as `outcome`; it waits again afterwards. A waiting task is
/// queued before it runs again.
fn ran_in_round(team: &mut Team, n: u32, id: u32, began: Timestamp, round: &RoundId, outcome: RunOutcome) {
    team.begin_run(
        &task(n),
        NewRun {
            id: run(id),
            at: began,
            session: None,
            rounds: vec![round.clone()],
        },
    )
    .unwrap();
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    if found.status() == TaskStatus::Waiting {
        found.transition(TaskStatus::Queued).unwrap();
    }
    found.transition(TaskStatus::Running).unwrap();
    found.end_run(at(400), RunEnd::Reported { outcome }).unwrap();
    found.transition(TaskStatus::Waiting).unwrap();
}

#[test]
fn a_member_whose_done_is_followed_by_a_sleeping_wake_up_run_is_published() {
    let round: RoundId = "round-20261119-090000-pi01".parse().unwrap();
    let mut team = per_item(PARALLEL);
    team.open_round(round.clone(), Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    ran_in_round(&mut team, 2, 2, at(10), &round, RunOutcome::Done);
    ran_in_round(&mut team, 2, 12, at(20), &round, RunOutcome::Sleeping);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-1/task-2-1.1"),
            publisher: task(2),
            publish: Publish::Open {
                items: vec![joining("1.1", "agents/claude-1/task-2-1.1")]
            },
        }]
    );
}

#[test]
fn a_member_whose_done_came_from_a_run_in_no_round_publishes_nothing() {
    let round: RoundId = "round-20261119-090000-pi03".parse().unwrap();
    let mut team = per_item(PARALLEL);
    team.open_round(round, Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    team.begin_run(
        &task(2),
        NewRun {
            id: run(2),
            at: at(10),
            session: None,
            rounds: Vec::new(),
        },
    )
    .unwrap();
    let (_, mut found) = team.find_mut(&task(2)).unwrap();
    found.transition(TaskStatus::Running).unwrap();
    found
        .end_run(
            at(400),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    found.transition(TaskStatus::Waiting).unwrap();

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_completed_fix_is_published_after_a_sleeping_message_run() {
    let mut team = per_item(PARALLEL);
    let head = "agents/claude-1/task-2-1.1";
    let round: RoundId = "round-20261229-160000-fix1".parse().unwrap();
    team.open_round(round.clone(), Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "1.1", "claude-1", head);
    review(&mut team, "1.1", 7, head);
    fix(&mut team, "1.1", "claude-1", head, 7, head);
    ran_in_round(&mut team, 2, 2, at(200), &round, RunOutcome::Done);
    ran_in_round(&mut team, 2, 12, at(250), &round, RunOutcome::Sleeping);

    assert_eq!(
        plan_publications(&team).unwrap(),
        [Publication {
            head_branch: branch(head),
            publisher: task(2),
            publish: Publish::Update {
                pr: pr(7, head),
                fixing: vec![item("1.1")],
                joining: Vec::new(),
            },
        }]
    );
}
