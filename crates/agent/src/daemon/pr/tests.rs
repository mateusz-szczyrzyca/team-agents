//! Which branches are published, and the text of a pull request.

use std::num::NonZeroU32;
use std::path::Path;

use agent_core::config::{AbsolutePath, Language};
use agent_core::ids::{BranchName, ItemId};
use agent_core::state::{
    CommitId, Crew, GateOutcome, GateRecord, GateResult, GateTree, ItemPhase, MergeMode, PrNumber, PullRequest, RunEnd,
    TaskListText, Team, TeamMembers, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_runtime::autopilot_prompts::AutopilotPrompts;

use super::{
    Joining, MAX_TITLE_CHARS, Publication, Publish, PullTextError, plan_publications, publisher_of_pr, pull_text,
};
use crate::fixtures::{LIST, at, investigator, member, normal, repo, task, team_id};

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

/// A solo team (`claude-1`, task 1) on `list`.
fn solo(list: &str) -> Team {
    Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list.to_owned()).unwrap(),
        Crew::solo(member(1, normal("claude-1"))).unwrap(),
    )
}

/// A team on `list` led by the coordinator `inv-opus` (task 1) with the members `claude-1` (task 2) and `claude-2`
/// (task 3).
fn led(list: &str) -> Team {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list.to_owned()).unwrap(),
        crew,
    )
}

/// Moves the task `n` through `statuses`.
fn go(team: &mut Team, n: u32, statuses: &[TaskStatus]) {
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    for status in statuses {
        found.transition(*status).unwrap();
    }
}

/// Task `n` ran and waits.
fn waits(team: &mut Team, n: u32) {
    go(team, n, &[TaskStatus::Running, TaskStatus::Waiting]);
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

/// Puts `id`, which is in progress, in review on `number`.
fn review(team: &mut Team, id: &str, number: u32, head: &str) {
    team.item_mut(item(id))
        .unwrap()
        .advance(ItemPhase::InReview {
            pr: pr(number, head),
            reviews: Vec::new(),
        })
        .unwrap();
}

/// Sends `id`, which is in review with a request for changes, back to `assignee` on `on`.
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

fn joining(id: &str, on: &str) -> Joining {
    Joining {
        item: item(id),
        branch: branch(on),
    }
}

#[test]
fn a_solo_agent_that_waits_with_its_item_in_progress_publishes_the_branch_of_the_item() {
    let mut team = solo(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-1-1.1");
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-1/task-1-1.1"),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("1.1", "agents/claude-1/task-1-1.1")]
            },
        }]
    );
}

#[test]
fn a_solo_agent_that_is_still_working_publishes_nothing() {
    let mut team = solo(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-1-1.1");
    go(&mut team, 1, &[TaskStatus::Running]);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_team_publishes_the_branch_of_its_coordinator_for_the_item_of_a_member_that_waits() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    waits(&mut team, 2);
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch(&format!("agents/inv-opus/{}", task(1))),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("1.1", "agents/claude-1/task-2-1.1")]
            },
        }]
    );
}

#[test]
fn a_member_that_is_still_working_is_not_published() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    go(&mut team, 2, &[TaskStatus::Running]);
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_coordinator_that_is_still_working_publishes_nothing() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    waits(&mut team, 2);
    go(&mut team, 1, &[TaskStatus::Running]);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn two_finished_members_go_in_one_pull_request_of_the_coordinators_branch() {
    let mut team = led(PARALLEL);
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
                    joining("2.1", "agents/claude-2/task-3-2.1")
                ]
            },
        }]
    );
}

#[test]
fn while_a_pull_request_of_the_coordinators_branch_is_in_review_a_finished_item_waits() {
    let mut team = led(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    let head = format!("agents/inv-opus/{}", task(1));
    review(&mut team, "1.1", 7, &head);
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    waits(&mut team, 2);
    waits(&mut team, 3);
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_fix_pass_that_is_over_updates_the_pull_request_and_the_finished_items_join_it() {
    let mut team = led(PARALLEL);
    let head = format!("agents/inv-opus/{}", task(1));
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    review(&mut team, "1.1", 7, &head);
    fix(&mut team, "1.1", "inv-opus", &head, 7, &head);
    start(&mut team, "2.1", "claude-2", "agents/claude-2/task-3-2.1");
    waits(&mut team, 2);
    waits(&mut team, 3);
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch(&head),
            publisher: task(1),
            publish: Publish::Update {
                pr: pr(7, &head),
                fixing: vec![item("1.1")],
                joining: vec![joining("2.1", "agents/claude-2/task-3-2.1")],
            },
        }]
    );
}

#[test]
fn a_fix_pass_the_coordinator_is_still_working_on_publishes_nothing() {
    let mut team = led(LIST);
    let head = format!("agents/inv-opus/{}", task(1));
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    review(&mut team, "1.1", 7, &head);
    fix(&mut team, "1.1", "inv-opus", &head, 7, &head);
    waits(&mut team, 2);
    go(&mut team, 1, &[TaskStatus::Running]);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_solo_agent_with_its_first_item_in_review_publishes_the_branch_of_its_second_on_its_own() {
    let mut team = solo(PARALLEL);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-1-1.1");
    review(&mut team, "1.1", 7, "agents/claude-1/task-1-1.1");
    start(&mut team, "2.1", "claude-1", "agents/claude-1/task-1-2.1");
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch("agents/claude-1/task-1-2.1"),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("2.1", "agents/claude-1/task-1-2.1")]
            },
        }]
    );
}

#[test]
fn items_that_are_pending_approved_or_done_publish_nothing() {
    let team = solo(LIST);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

// ---- the text -------------------------------------------------------------------------------------------------

/// The texts of this repository's `prompts/`.
async fn texts() -> AutopilotPrompts {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    AutopilotPrompts::load(&dir, &Language::default()).await.unwrap()
}

fn gate(outcome: GateOutcome) -> GateRecord {
    GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head: "26b65de0123456789abcdef0123456789abcdef0".parse::<CommitId>().unwrap(),
            finished_at: at(90),
            outcome,
            log: AbsolutePath::try_from("/home/dev/agents/tasks/gate-1.log".to_owned()).unwrap(),
            check: None,
        },
    }
}

#[tokio::test]
async fn the_title_names_the_item_and_the_description_has_its_text_its_expected_result_and_its_checks() {
    let team = solo(LIST);

    let text = pull_text(
        &texts().await,
        &team,
        &repo(),
        &[item("1.1")],
        &gate(GateOutcome::Passed),
    )
    .unwrap();

    assert_eq!(text.title, "Item 1.1: The first item");
    assert!(text.body.contains("## 1.1 — The first item"), "{}", text.body);
    assert!(text.body.contains("Do it."), "{}", text.body);
    assert!(text.body.contains("### Expected result\n\n- it works"), "{}", text.body);
    assert!(text.body.contains("### Checks\n\n- run it"), "{}", text.body);
}

#[tokio::test]
async fn the_description_names_the_team_the_repository_and_what_the_gate_said() {
    let team = solo(LIST);

    let text = pull_text(
        &texts().await,
        &team,
        &repo(),
        &[item("1.1")],
        &gate(GateOutcome::Passed),
    )
    .unwrap();

    assert!(text.body.contains(team_id(0).as_str()), "{}", text.body);
    assert!(text.body.contains("team-agents"), "{}", text.body);
    assert!(text.body.contains("passed at 26b65de"), "{}", text.body);
}

#[tokio::test]
async fn an_item_without_an_expected_result_or_checks_has_neither_heading() {
    let team = solo(LIST);

    let text = pull_text(
        &texts().await,
        &team,
        &repo(),
        &[item("1.2")],
        &gate(GateOutcome::Passed),
    )
    .unwrap();

    assert!(text.body.contains("## 1.2 — The second item"), "{}", text.body);
    assert!(!text.body.contains("Expected result"), "{}", text.body);
    assert!(!text.body.contains("### Checks"), "{}", text.body);
}

#[tokio::test]
async fn two_items_share_one_title_and_one_description_in_their_order() {
    let team = solo(LIST);

    let text = pull_text(
        &texts().await,
        &team,
        &repo(),
        &[item("1.1"), item("1.2")],
        &gate(GateOutcome::Passed),
    )
    .unwrap();

    assert_eq!(text.title, "Item 1.1, 1.2: The first item; The second item");
    let first = text.body.find("## 1.1").unwrap();
    let second = text.body.find("## 1.2").unwrap();
    assert!(first < second, "{}", text.body);
}

#[tokio::test]
async fn a_long_title_is_cut_at_a_character_and_stays_on_one_line() {
    let long = format!("{}\n", "ż".repeat(MAX_TITLE_CHARS * 2));
    let list = format!("Build.\n\n1. First\n[ ] 1.1 {long}    Do it.\n");
    let team = solo(&list);

    let text = pull_text(
        &texts().await,
        &team,
        &repo(),
        &[item("1.1")],
        &gate(GateOutcome::Passed),
    )
    .unwrap();

    assert_eq!(text.title.chars().count(), MAX_TITLE_CHARS);
    assert!(!text.title.contains('\n'));
    assert!(text.title.starts_with("Item 1.1: żż"));
}

#[tokio::test]
async fn a_pull_request_for_no_item_or_an_item_the_list_does_not_have_is_refused() {
    let team = solo(LIST);
    let texts = texts().await;
    let gate = gate(GateOutcome::Passed);

    let none = pull_text(&texts, &team, &repo(), &[], &gate).unwrap_err();
    let unknown = pull_text(&texts, &team, &repo(), &[item("9.9")], &gate).unwrap_err();

    assert!(matches!(none, PullTextError::NoItems), "{none:?}");
    assert!(
        matches!(unknown, PullTextError::NoSuchItem { item: found } if found == item("9.9")),
        "{unknown:?}"
    );
}

#[tokio::test]
async fn every_item_description_includes_the_durable_unpushed_base_evidence() {
    use agent_core::state::UnpushedBase;
    use std::num::NonZeroU64;
    let texts = texts().await;
    let mut team = solo(LIST);
    let gate = gate(GateOutcome::Passed);
    for id in [item("1.1"), item("1.2")] {
        assert!(
            !pull_text(&texts, &team, &repo(), &[id], &gate)
                .unwrap()
                .body
                .contains("## Unpushed base")
        );
    }
    team.record_unpushed_base(UnpushedBase {
        branch: branch("main"),
        count: NonZeroU64::new(2).unwrap(),
        first: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap(),
        subject: "Żółć unpublished".to_owned(),
    });
    let team: Team = serde_json::from_value(serde_json::to_value(team).unwrap()).unwrap();
    for id in [item("1.1"), item("1.2")] {
        let body = pull_text(&texts, &team, &repo(), &[id], &gate).unwrap().body;
        let section = body
            .split_once("## Unpushed base")
            .map(|(_, section)| format!("## Unpushed base{section}\n"));
        assert_eq!(section.as_deref(), Some(include_str!("description/unpushed.md")));
    }
}

#[test]
fn delivery_waiter_never_joins_publication_or_the_owning_prs_fix_pass() {
    use agent_core::state::RoundEnd;
    let mut team = led(PARALLEL);
    let first = "round-20261111-153001-q1w2".parse().unwrap();
    let second: agent_core::ids::RoundId = "round-20261111-153002-q1w2".parse().unwrap();
    team.open_round(first, Some(item("1.1")), at(0)).unwrap();
    team.open_round(second.clone(), Some(item("2.1")), at(0)).unwrap();
    start(&mut team, "1.1", "claude-1", "actual-pr");
    start(&mut team, "2.1", "claude-2", "empty-item");
    let owning = pr(7, "actual-pr");
    team.item_mut(item("1.1"))
        .unwrap()
        .advance(ItemPhase::InReview {
            pr: owning.clone(),
            reviews: Vec::new(),
        })
        .unwrap();
    waits(&mut team, 1);
    waits(&mut team, 2);
    waits(&mut team, 3);
    team.deliver_round(&second, owning.number).unwrap();
    assert_eq!(plan_publications(&team).unwrap(), Vec::new());
    fix(&mut team, "1.1", "claude-1", "actual-pr", 7, "actual-pr");
    assert_eq!(
        plan_publications(&team).unwrap(),
        vec![Publication {
            head_branch: branch("actual-pr"),
            publisher: task(1),
            publish: Publish::Update {
                pr: owning,
                fixing: vec![item("1.1")],
                joining: Vec::new()
            },
        }]
    );
    team.close_round(&second, at(20), RoundEnd::Abandoned).unwrap();
}

#[test]
fn delivery_waiter_whose_round_a_stop_abandoned_is_not_published_again() {
    use agent_core::state::RoundEnd;
    let mut team = led(PARALLEL);
    let first = "round-20261111-153001-q1w2".parse().unwrap();
    let second: agent_core::ids::RoundId = "round-20261111-153002-q1w2".parse().unwrap();
    team.open_round(first, Some(item("1.1")), at(0)).unwrap();
    team.open_round(second.clone(), Some(item("2.1")), at(0)).unwrap();
    start(&mut team, "1.1", "claude-1", "actual-pr");
    start(&mut team, "2.1", "claude-2", "empty-item");
    let owning = pr(7, "actual-pr");
    team.item_mut(item("1.1"))
        .unwrap()
        .advance(ItemPhase::InReview {
            pr: owning.clone(),
            reviews: Vec::new(),
        })
        .unwrap();
    waits(&mut team, 1);
    waits(&mut team, 2);
    waits(&mut team, 3);
    team.deliver_round(&second, owning.number).unwrap();
    team.close_round(&second, at(20), RoundEnd::Abandoned).unwrap();
    assert_eq!(plan_publications(&team).unwrap(), Vec::new());
}

#[test]
fn a_returned_delivery_publishes_independently_of_the_closed_prs_occupied_branch() {
    let mut team = led(PARALLEL);
    let integration = format!("agents/inv-opus/{}", task(1));
    let first = "round-20261111-153001-q1w2".parse().unwrap();
    let second = "round-20261111-153002-q1w2".parse().unwrap();
    let fresh: agent_core::ids::RoundId = "round-20261111-153003-q1w2".parse().unwrap();
    team.open_round(first, Some(item("1.1")), at(0)).unwrap();
    team.open_round(second, Some(item("2.1")), at(0)).unwrap();
    start(&mut team, "1.1", "claude-1", "first-work");
    start(&mut team, "2.1", "claude-2", "returned-work");
    review(&mut team, "1.1", 7, &integration);
    waits(&mut team, 1);
    waits(&mut team, 2);
    waits(&mut team, 3);
    let waiting = team.round_of(item("2.1")).unwrap().id().clone();
    team.deliver_round(&waiting, pr(7, &integration).number).unwrap();
    team.end_delivery(&waiting, at(20)).unwrap();
    team.open_round(fresh.clone(), Some(item("2.1")), at(21)).unwrap();
    assert_eq!(
        plan_publications(&team).unwrap(),
        vec![Publication {
            head_branch: branch(&format!("{integration}-2.1-{fresh}")),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("2.1", "returned-work")]
            }
        }]
    );
}

#[test]
fn an_observed_closed_delivery_waits_for_its_replacement_round_before_publication() {
    let mut team = led(PARALLEL);
    let integration = format!("agents/inv-opus/{}", task(1));
    team.open_round("round-20261111-153001-q1w2".parse().unwrap(), Some(item("1.1")), at(0))
        .unwrap();
    team.open_round("round-20261111-153002-q1w2".parse().unwrap(), Some(item("2.1")), at(0))
        .unwrap();
    start(&mut team, "1.1", "claude-1", "first-work");
    start(&mut team, "2.1", "claude-2", "returned-work");
    review(&mut team, "1.1", 7, &integration);
    waits(&mut team, 1);
    waits(&mut team, 2);
    waits(&mut team, 3);
    let waiting = team.round_of(item("2.1")).unwrap().id().clone();
    team.deliver_round(&waiting, pr(7, &integration).number).unwrap();
    team.end_delivery(&waiting, at(20)).unwrap();
    assert_eq!(plan_publications(&team).unwrap(), Vec::new());
}

/// Task `n` ran once, ended with `STATUS: DONE`, and waits.
fn reports_done(team: &mut Team, n: u32) {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    found.transition(TaskStatus::Running).unwrap();
    found.begin_run(crate::fixtures::run(n), at(10), None).unwrap();
    found
        .end_run(
            at(11),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    found.transition(TaskStatus::Waiting).unwrap();
}

/// The publication of the coordinator's branch with item 1.1 of `claude-1`.
fn first_item_of_the_coordinator() -> Vec<Publication> {
    vec![Publication {
        head_branch: branch(&format!("agents/inv-opus/{}", task(1))),
        publisher: task(1),
        publish: Publish::Open {
            items: vec![joining("1.1", "agents/claude-1/task-2-1.1")],
        },
    }]
}

#[test]
fn the_item_of_a_stopped_member_joins_when_the_coordinator_reported_done() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    go(&mut team, 2, &[TaskStatus::Running, TaskStatus::Stopped]);
    reports_done(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), first_item_of_the_coordinator());
}

#[test]
fn the_item_of_a_stopped_member_waits_while_the_coordinator_has_not_reported_done() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    go(&mut team, 2, &[TaskStatus::Running, TaskStatus::Stopped]);
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn the_item_of_an_agent_no_longer_in_the_crew_joins_when_the_coordinator_reported_done() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-9", "agents/claude-1/task-2-1.1");
    reports_done(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), first_item_of_the_coordinator());
}

#[test]
fn the_item_of_a_failed_member_waits_even_when_the_coordinator_reported_done() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    go(&mut team, 2, &[TaskStatus::Running, TaskStatus::Failed]);
    reports_done(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[tokio::test]
async fn split_description_records_authority_tier_executor_and_sibling_pull_requests() {
    let texts = texts().await;
    let mut team = solo(LIST);
    team.open_round("round-20261111-153001-q1w2".parse().unwrap(), Some(item("1.1")), at(0))
        .unwrap();
    start(&mut team, "1.1", "claude-1", "part-a");
    let plan = serde_json::from_value(serde_json::json!({
        "parent":"1.1", "approved_by":"harness", "parts":[
            {"title":"Résumé", "delivers":"Guide", "checks":"Read", "depends_on":[], "tier":"normal"},
            {"title":"Second", "delivers":"Guide", "checks":"Read", "depends_on":["a"], "tier":"investigator"}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let body = pull_text(&texts, &team, &repo(), &[item("1.1")], &gate(GateOutcome::Passed))
        .unwrap()
        .body;
    let section = body.split_once("## Split").map(|(_, tail)| format!("## Split{tail}\n"));
    assert_eq!(section.as_deref(), Some(include_str!("description/split.md")));
}

/// A team whose coordinator holds the investigator item after a member's item.
fn coordinator_item() -> Team {
    let mut team = led("Build the things.\n\n3. Third\n[ ] 3.1 Investigator work\nTier: investigator\n");
    start(
        &mut team,
        "3.1",
        "inv-opus",
        &format!("agents/inv-opus/{}-3.1", task(1)),
    );
    waits(&mut team, 1);
    team
}

#[test]
fn the_coordinators_own_item_publishes_the_branch_of_the_item() {
    let team = coordinator_item();
    let own = format!("agents/inv-opus/{}-3.1", task(1));

    assert_eq!(
        plan_publications(&team).unwrap(),
        [Publication {
            head_branch: branch(&own),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("3.1", &own)]
            },
        }]
    );
}

#[test]
fn a_members_item_still_publishes_the_integration_branch() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    waits(&mut team, 2);
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), first_item_of_the_coordinator());
}

#[test]
fn a_selected_fix_defers_the_same_leads_unrelated_item_until_back_in_review() {
    let mut team = solo(PARALLEL);
    let fixed = "agents/claude-1/task-1-1.1";
    let other = "agents/claude-1/task-1-2.1";
    start(&mut team, "1.1", "claude-1", fixed);
    review(&mut team, "1.1", 7, fixed);
    fix(&mut team, "1.1", "claude-1", fixed, 7, fixed);
    start(&mut team, "2.1", "claude-1", other);
    waits(&mut team, 1);

    assert_eq!(
        agent_core::decide::fix::current_fix(&team, "claude-1"),
        Some(item("1.1"))
    );
    assert_eq!(
        plan_publications(&team).unwrap(),
        [Publication {
            head_branch: branch(fixed),
            publisher: task(1),
            publish: Publish::Update {
                pr: pr(7, fixed),
                fixing: vec![item("1.1")],
                joining: Vec::new(),
            },
        }]
    );

    review(&mut team, "1.1", 7, fixed);
    assert_eq!(
        plan_publications(&team).unwrap(),
        [Publication {
            head_branch: branch(other),
            publisher: task(1),
            publish: Publish::Open {
                items: vec![joining("2.1", other)],
            },
        }]
    );
}

#[test]
fn integration_team_publication_publisher_is_coordinator_task() {
    let mut team = led(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    waits(&mut team, 1);
    waits(&mut team, 2);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].publisher, task(1));
    let head = format!("agents/inv-opus/{}", task(1));
    assert_eq!(publisher_of_pr(&team, &pr(7, &head)), Some(task(1)));
}

#[test]
fn solo_team_publication_publisher_is_solo_task() {
    let mut team = solo(LIST);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-1-1.1");
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].publisher, task(1));
    assert_eq!(
        publisher_of_pr(&team, &pr(7, "agents/claude-1/task-1-1.1")),
        Some(task(1))
    );
}

/// The round the item 1.1 of the tests of the window is served in.
fn item_round() -> agent_core::ids::RoundId {
    "round-20261119-090000-one1".parse().unwrap()
}

/// A team on `PARALLEL` whose item 1.1 is in progress with `claude-1` (task 2) in the round [`item_round`].
fn working_on_round() -> Team {
    let mut team = led(PARALLEL);
    team.open_round(item_round(), Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    team
}

/// Task `n` began run `run_id` at `began` in the round [`item_round`]. It ended as `end`, and waits again when it ended;
/// `None` leaves the run going.
fn ran(team: &mut Team, n: u32, run_id: u32, began: Timestamp, end: Option<RunEnd>) {
    use agent_core::state::NewRun;
    team.begin_run(
        &task(n),
        NewRun {
            id: crate::fixtures::run(run_id),
            at: began,
            session: None,
            rounds: vec![item_round()],
        },
    )
    .unwrap();
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    if found.status() == TaskStatus::Waiting {
        found.transition(TaskStatus::Queued).unwrap();
    }
    found.transition(TaskStatus::Running).unwrap();
    if let Some(end) = end {
        found.end_run(at(299), end).unwrap();
        found.transition(TaskStatus::Waiting).unwrap();
    }
}

/// The end of a run that reported `outcome`.
fn reported(outcome: agent_core::status::RunOutcome) -> RunEnd {
    RunEnd::Reported { outcome }
}

/// Whether the member of task 2 finished item 1.1 of `team` since it was last sent back.
fn finished(team: &Team) -> bool {
    let progress = team.item(item("1.1")).unwrap();
    let (_, member) = team.find(&task(2)).unwrap();
    super::finished_since_sent_back(team, progress, member.runs())
}

#[test]
fn finished_since_sent_back_is_true_when_the_only_run_ended_done() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));

    assert!(finished(&team));
}

#[test]
fn finished_since_sent_back_is_true_when_a_sleeping_run_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Sleeping)));

    assert!(finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_when_a_failed_run_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Failed)));

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_when_a_questions_run_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Questions)));

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_when_a_run_without_status_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(RunEnd::NoStatus { exit_code: Some(0) }));

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_when_a_run_still_going_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), None);

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_when_only_sleeping_runs_are_left() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Sleeping)));

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_for_a_done_run_before_the_item_was_sent_back() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    review(&mut team, "1.1", 7, "agents/claude-1/task-2-1.1");
    fix(
        &mut team,
        "1.1",
        "claude-1",
        "agents/claude-1/task-2-1.1",
        7,
        "agents/claude-1/task-2-1.1",
    );

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_true_for_a_done_run_after_the_item_was_sent_back() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    review(&mut team, "1.1", 7, "agents/claude-1/task-2-1.1");
    fix(
        &mut team,
        "1.1",
        "claude-1",
        "agents/claude-1/task-2-1.1",
        7,
        "agents/claude-1/task-2-1.1",
    );
    ran(&mut team, 2, 2, at(200), Some(reported(RunOutcome::Done)));

    assert!(finished(&team));
}

/// The round of item 2.1 in the tests that hold two items of one member.
fn other_round() -> agent_core::ids::RoundId {
    "round-20261119-090001-oth2".parse().unwrap()
}

/// Task `n` began run `run_id` at `began` in the rounds `rounds`, the empty list for a run in no round. It ended as `end`,
/// and waits again when it ended; `None` leaves the run going.
fn ran_in(
    team: &mut Team,
    n: u32,
    run_id: u32,
    began: Timestamp,
    rounds: Vec<agent_core::ids::RoundId>,
    end: Option<RunEnd>,
) {
    use agent_core::state::NewRun;
    team.begin_run(
        &task(n),
        NewRun {
            id: crate::fixtures::run(run_id),
            at: began,
            session: None,
            rounds,
        },
    )
    .unwrap();
    let (_, mut found) = team.find_mut(&task(n)).unwrap();
    if found.status() == TaskStatus::Waiting {
        found.transition(TaskStatus::Queued).unwrap();
    }
    found.transition(TaskStatus::Running).unwrap();
    if let Some(end) = end {
        found.end_run(at(299), end).unwrap();
        found.transition(TaskStatus::Waiting).unwrap();
    }
}

#[test]
fn holder_reported_done_judges_the_item_in_hand_not_the_first_item_the_member_holds() {
    use agent_core::status::RunOutcome;
    let mut team = led(PARALLEL);
    team.open_round(item_round(), Some(item("1.1")), at(1)).unwrap();
    team.open_round(other_round(), Some(item("2.1")), at(1)).unwrap();
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    start(&mut team, "2.1", "claude-1", "agents/claude-1/task-2-2.1");
    review(&mut team, "2.1", 8, "agents/inv-opus/task-1");
    fix(
        &mut team,
        "2.1",
        "claude-1",
        "agents/claude-1/task-2-2.1",
        8,
        "agents/inv-opus/task-1",
    );
    ran_in(
        &mut team,
        2,
        2,
        at(200),
        vec![other_round()],
        Some(reported(RunOutcome::Done)),
    );
    let (_, member) = team.find(&task(2)).unwrap();
    let progress = team.item(item("2.1")).unwrap();

    assert!(super::holder_reported_done(&team, progress, member));
}

#[test]
fn holder_reported_done_reads_the_last_run_when_the_items_round_is_closed() {
    use agent_core::state::RoundEnd;
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Sleeping)));
    team.close_round(&item_round(), at(30), RoundEnd::Abandoned).unwrap();
    let (_, member) = team.find(&task(2)).unwrap();
    let progress = team.item(item("1.1")).unwrap();

    assert!(!super::holder_reported_done(&team, progress, member));
}

#[test]
fn finished_since_sent_back_is_false_for_a_done_run_in_no_round() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran_in(&mut team, 2, 2, at(10), Vec::new(), Some(reported(RunOutcome::Done)));

    assert!(!finished(&team));
}

#[test]
fn finished_since_sent_back_is_false_for_a_done_run_of_another_items_round() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    team.open_round(other_round(), Some(item("2.1")), at(1)).unwrap();
    ran_in(
        &mut team,
        2,
        2,
        at(10),
        vec![other_round()],
        Some(reported(RunOutcome::Done)),
    );

    assert!(!finished(&team));
}

#[test]
fn a_fix_pass_is_updated_when_its_holder_slept_after_the_done_that_follows_the_fix_request() {
    use agent_core::status::RunOutcome;
    let head = format!("agents/inv-opus/{}", task(1));
    let mut team = led(PARALLEL);
    team.open_round(item_round(), Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    review(&mut team, "1.1", 7, &head);
    fix(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1", 7, &head);
    ran(&mut team, 2, 2, at(200), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(250), Some(reported(RunOutcome::Sleeping)));
    waits(&mut team, 1);

    let plan = plan_publications(&team).unwrap();

    assert_eq!(
        plan,
        [Publication {
            head_branch: branch(&head),
            publisher: task(1),
            publish: Publish::Update {
                pr: pr(7, &head),
                fixing: vec![item("1.1")],
                joining: Vec::new(),
            },
        }]
    );
}

#[test]
fn a_fix_pass_is_not_updated_when_its_holder_failed_after_a_done_of_another_held_item() {
    use agent_core::status::RunOutcome;
    let head = format!("agents/inv-opus/{}", task(1));
    let mut team = led(PARALLEL);
    team.open_round(item_round(), Some(item("2.1")), at(1)).unwrap();
    team.open_round(other_round(), Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "2.1", "claude-1", "agents/claude-1/task-2-2.1");
    review(&mut team, "2.1", 7, &head);
    fix(&mut team, "2.1", "claude-1", "agents/claude-1/task-2-2.1", 7, &head);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    ran_in(
        &mut team,
        2,
        2,
        at(10),
        vec![other_round()],
        Some(reported(RunOutcome::Done)),
    );
    ran_in(
        &mut team,
        2,
        3,
        at(200),
        vec![item_round()],
        Some(reported(RunOutcome::Failed)),
    );
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

#[test]
fn a_fix_pass_is_not_updated_when_a_done_before_the_fix_request_is_followed_by_a_failed_fix_run() {
    use agent_core::status::RunOutcome;
    let head = format!("agents/inv-opus/{}", task(1));
    let mut team = led(PARALLEL);
    team.open_round(item_round(), Some(item("2.1")), at(1)).unwrap();
    team.open_round(other_round(), Some(item("1.1")), at(1)).unwrap();
    start(&mut team, "2.1", "claude-1", "agents/claude-1/task-2-2.1");
    ran_in(
        &mut team,
        2,
        2,
        at(10),
        vec![item_round()],
        Some(reported(RunOutcome::Done)),
    );
    review(&mut team, "2.1", 7, &head);
    fix(&mut team, "2.1", "claude-1", "agents/claude-1/task-2-2.1", 7, &head);
    start(&mut team, "1.1", "claude-1", "agents/claude-1/task-2-1.1");
    ran_in(
        &mut team,
        2,
        3,
        at(150),
        vec![other_round()],
        Some(reported(RunOutcome::Done)),
    );
    ran_in(
        &mut team,
        2,
        4,
        at(200),
        vec![item_round()],
        Some(reported(RunOutcome::Failed)),
    );
    waits(&mut team, 1);

    assert_eq!(plan_publications(&team).unwrap(), []);
}

/// Whether the member of task 2 reported DONE in its newest run begun at or after `since` that did not end sleeping.
fn done_since_for(team: &Team, since: Timestamp) -> bool {
    let (_, member) = team.find(&task(2)).unwrap();
    super::done_since(member.runs(), since)
}

#[test]
fn done_since_is_true_for_a_done_run_begun_at_the_time() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));

    assert!(done_since_for(&team, at(10)));
}

#[test]
fn done_since_is_true_when_a_sleeping_wake_up_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Sleeping)));

    assert!(done_since_for(&team, at(5)));
}

#[test]
fn done_since_is_false_for_a_done_run_begun_before_the_time() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));

    assert!(!done_since_for(&team, at(15)));
}

#[test]
fn done_since_is_false_when_only_sleeping_runs_began_since_the_time() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Sleeping)));

    assert!(!done_since_for(&team, at(15)));
}

#[test]
fn done_since_is_false_when_a_questions_run_follows_the_done_run() {
    use agent_core::status::RunOutcome;
    let mut team = working_on_round();
    ran(&mut team, 2, 2, at(10), Some(reported(RunOutcome::Done)));
    ran(&mut team, 2, 3, at(20), Some(reported(RunOutcome::Questions)));

    assert!(!done_since_for(&team, at(5)));
}
