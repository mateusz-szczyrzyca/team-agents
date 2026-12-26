//! Contracts of the "Teams now" tables: one block per open team, its rounds and its tasks.

use super::*;
use std::num::NonZeroU32;
use std::str::FromStr;

use crate::running_now::{Doing, What};
use crate::when::shown;
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, RunStart, RunWhy};
use agent_core::ids::{BranchName, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::Completion;
use agent_core::state::{
    Crew, ItemPhase, Member, MergeMode, Participant, PrNumber, PullRequest, RoundEnd, TaskListText,
};
use agent_core::state::{Review, ReviewOutcome};
use agent_core::status::ReviewVerdict;
use agent_core::status::TaskStatus;

const TEAM: &str = "team-20261130-120000-aaaa";
const TASK: &str = "task-20261130-120000-aaaa";
const ROUND: &str = "round-20261130-120000-aaaa";
const LIST: &str = "Short desc: Build <日本語>\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n[ ] 1.2 Next\n";

/// The timestamp of the fixture facts.
fn at(text: &str) -> Timestamp {
    text.parse().expect("fixture timestamp")
}

/// A solo team of `list` whose member is `status`; the member of a `Running` team starts its run.
fn team_with(list: &str, merge: MergeMode, status: TaskStatus) -> Team {
    let mut member = Member::new(
        TASK.parse().expect("task id"),
        Participant::Normal("codex-1".parse().expect("agent name")),
    );
    member.transition(TaskStatus::Running).expect("first run");
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    Team::new(
        TEAM.parse().expect("team id"),
        "example".parse().expect("repository"),
        at("2026-11-30T12:00:00Z"),
        merge,
        TaskListText::new(list.into()).expect("task list"),
        Crew::solo(member).expect("solo crew"),
    )
}

/// The usual fixture team: two items, one member with `status`.
fn team(merge: MergeMode, status: TaskStatus) -> Team {
    team_with(LIST, merge, status)
}

/// Starts `item` of `team` with the fixture member.
fn start_item(team: &mut Team, item: &str) {
    team.item_mut(item.parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::InProgress {
            assignee: "codex-1".parse().expect("agent name"),
            branch: "feature".parse().expect("branch"),
        })
        .expect("item starts");
}

/// Opens a pull request `number` for `item` of `team`, which is in review.
fn put_in_review(team: &mut Team, item: &str, number: u32) {
    start_item(team, item);
    team.item_mut(item.parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::InReview {
            pr: PullRequest {
                number: PrNumber::new(NonZeroU32::new(number).expect("non-zero number")),
                branch: "feature".parse().expect("branch"),
                opened_at: at("2026-11-30T12:00:05Z"),
            },
            reviews: vec![],
        })
        .expect("item goes to review");
}

/// The facts of `team` without a repository link and without drafts.
fn facts(team: &Team) -> TeamFacts<'_> {
    TeamFacts {
        team,
        repo: None,
        drafts: BTreeMap::new(),
    }
}

/// The start of a run of the fixture member.
fn run_start(task: &str) -> RunStart {
    RunStart {
        run: RunId::from_str("run-20261130-120000-0001").expect("run id"),
        team: TeamId::from_str(TEAM).expect("team id"),
        task: TaskId::from_str(task).expect("task id"),
        at: at("2026-11-30T12:01:00Z"),
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Member,
        rounds: vec![],
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: AbsolutePath::from_str("/work/a").expect("absolute path"),
        branch: BranchName::from_str("agents/codex-1/task").expect("branch"),
        session: None,
    }
}

/// The running row of the fixture member with its newest tool call `doing`.
fn row(doing: Option<Doing>) -> RunningRow {
    RunningRow {
        start: run_start(TASK),
        doing,
    }
}

/// A command of `text` made at the fixture time.
fn command(text: String) -> Doing {
    Doing {
        at: at("2026-11-30T12:02:00Z"),
        what: What::Command(text),
    }
}

#[test]
fn a_team_row_has_its_id_repo_autopilot_counts_and_task() {
    let mut autopilot = team(MergeMode::Autopilot, TaskStatus::Waiting);
    start_item(&mut autopilot, "1.1");
    let html = render(&[facts(&autopilot)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("data-team=\"team-20261130-120000-aaaa\""));
    assert!(html.contains("href=\"/team/team-20261130-120000-aaaa\""));
    assert!(html.contains("<td>example</td>"));
    assert!(html.contains("<td>ON</td>"));
    assert!(html.contains(
        "<td class=\"num\">1</td><td class=\"num\">1</td><td class=\"num\">0</td><td class=\"num\">0</td><td class=\"num\">0</td>"
    ));
    assert!(html.contains("href=\"/task/task-20261130-120000-aaaa\">Build &lt;日本語&gt;</a>"));

    let no_merge = team(MergeMode::NoMerge, TaskStatus::Waiting);
    let html = render(&[facts(&no_merge)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("<td>OFF</td>"));
    assert!(!html.contains("<td>ON</td>"));
}

#[test]
fn only_open_rounds_are_listed_with_item_state_pr_and_start() {
    let mut team = team(MergeMode::NoMerge, TaskStatus::Running);
    team.open_round(
        ROUND.parse().expect("round id"),
        Some("1.1".parse().expect("item id")),
        at("2026-11-30T12:00:01Z"),
    )
    .expect("round opens");
    put_in_review(&mut team, "1.1", 7);
    let closed = "round-20261130-120002-bbbb";
    team.open_round(
        closed.parse().expect("round id"),
        Some("1.2".parse().expect("item id")),
        at("2026-11-30T12:00:02Z"),
    )
    .expect("second round opens");
    team.close_round(
        &closed.parse().expect("round id"),
        at("2026-11-30T12:00:03Z"),
        RoundEnd::Abandoned,
    )
    .expect("second round closes");
    let mut drafts = BTreeMap::new();
    drafts.insert(ROUND.parse().expect("round id"), DraftPull::Open);
    let facts = TeamFacts {
        team: &team,
        repo: None,
        drafts,
    };
    let html = render(&[facts], &[], Zone::Utc, None).into_string();
    assert!(html.contains("href=\"/round/round-20261130-120000-aaaa\""));
    assert!(html.contains("<td>item 1.1</td>"));
    assert!(html.contains("<td>open</td>"));
    assert!(html.contains("PR #7 (draft), in review"));
    assert!(html.contains(&shown(Zone::Utc, at("2026-11-30T12:00:01Z"), None)));
    assert!(!html.contains(closed));
}

#[test]
fn a_round_without_a_pull_request_says_only_local() {
    let mut team = team(MergeMode::NoMerge, TaskStatus::Running);
    team.open_round(
        ROUND.parse().expect("round id"),
        Some("1.1".parse().expect("item id")),
        at("2026-11-30T12:00:01Z"),
    )
    .expect("round opens");
    start_item(&mut team, "1.1");
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("only local"));
    assert!(!html.contains("PR #"));
}

#[test]
fn a_team_without_an_open_round_says_so() {
    let team = team(MergeMode::NoMerge, TaskStatus::Waiting);
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("no open round"));
}

#[test]
fn every_member_is_a_task_row_with_role_agent_and_status() {
    let team = team(MergeMode::NoMerge, TaskStatus::Waiting);
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("href=\"/task/task-20261130-120000-aaaa\""));
    assert!(html.contains(&format!("<td>{}</td>", Role::Solo.as_str())));
    assert!(html.contains("href=\"/model/codex-1\""));
    assert!(html.contains("data-state-word=\"waiting\""));
}

#[test]
fn a_running_task_shows_its_command_cut_to_50_characters() {
    let team = team(MergeMode::NoMerge, TaskStatus::Running);
    let whole = "c".repeat(49);
    let html = render(&[facts(&team)], &[row(Some(command(whole.clone())))], Zone::Utc, None).into_string();
    assert!(html.contains(&format!("<code class=\"command\">{whole}</code>")));

    let long = "x".repeat(80);
    let html = render(&[facts(&team)], &[row(Some(command(long.clone())))], Zone::Utc, None).into_string();
    let cut = format!("{}…", "x".repeat(49));
    assert!(html.contains(&format!("<code class=\"command\">{cut}</code>")));
    assert!(html.contains(&format!("title=\"{long}\"")));

    let html = render(&[facts(&team)], &[row(None)], Zone::Utc, None).into_string();
    assert!(html.contains("<span data-doing>starting</span>"));

    let waiting = team_with(LIST, MergeMode::NoMerge, TaskStatus::Waiting);
    let html = render(&[facts(&waiting)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("<td class=\"doing\"></td>"));
    assert!(!html.contains("starting"));
}

#[test]
fn closed_teams_are_not_shown_and_no_team_says_no_team_is_working() {
    let closed = team_with(
        "Short desc: Done\n\nCompleted.\n\n1. Work\n[x] 1.1 Finish\n[x] 1.2 Next\n",
        MergeMode::NoMerge,
        TaskStatus::Done,
    );
    let html = render(&[facts(&closed)], &[], Zone::Utc, None).into_string();
    assert!(!html.contains("data-team="));
    assert!(html.contains("No team is working."));
}

#[tokio::test]
async fn an_unreadable_history_leaves_doing_empty() {
    let directory = tempfile::tempdir().expect("temp dir");
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .expect("UTF-8 temp path")
            .parse::<AbsolutePath>()
            .expect("absolute path"),
    );
    std::fs::write(home.history_file(), b"not a database").expect("garbage history");
    let mut state = State::new();
    state
        .insert_team(team(MergeMode::NoMerge, TaskStatus::Running))
        .expect("team inserts");
    let html = block(&home, &state).await.into_string();
    assert!(html.contains("data-team=\"team-20261130-120000-aaaa\""));
    assert!(html.contains("<td class=\"doing\"></td>"));
    assert!(!html.contains("starting"));
}

const LIST_NO_ITEMS: &str = "Short desc: Whole\n\nWork.\n";
const LIST_FOUR: &str = "Short desc: Counts\n\nWork.\n\n1. Work\n[ ] 1.1 A\n[ ] 1.2 B\n[ ] 1.3 C\n[ ] 1.4 D\n";

/// The pull request `number` of the fixtures, opened at the fixture time.
fn pull_request(number: u32) -> PullRequest {
    PullRequest {
        number: PrNumber::new(NonZeroU32::new(number).expect("non-zero number")),
        branch: "feature".parse().expect("branch"),
        opened_at: at("2026-11-30T12:00:05Z"),
    }
}

/// A review of `reviewer` with `verdict`, submitted at the fixture time.
fn review(reviewer: &str, verdict: ReviewVerdict) -> Review {
    Review {
        reviewer: reviewer.parse().expect("investigator name"),
        task: "task-20261130-120000-cccc".parse().expect("task id"),
        requested_at: at("2026-11-30T12:00:05Z"),
        outcome: ReviewOutcome::Submitted {
            verdict,
            at: at("2026-11-30T12:00:06Z"),
        },
    }
}

/// A solo team with `id`, created at `created`, whose member is `task` and is `status`.
fn team_of(id: &str, created: &str, task: &str, status: TaskStatus) -> Team {
    let mut member = Member::new(
        task.parse().expect("task id"),
        Participant::Normal("codex-1".parse().expect("agent name")),
    );
    member.transition(TaskStatus::Running).expect("first run");
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    Team::new(
        id.parse().expect("team id"),
        "example".parse().expect("repository"),
        at(created),
        MergeMode::NoMerge,
        TaskListText::new(LIST.into()).expect("task list"),
        Crew::solo(member).expect("solo crew"),
    )
}

#[test]
fn teams_are_listed_newest_first() {
    let older = team_of(
        "team-20261130-120000-aaaa",
        "2026-11-30T12:00:00Z",
        TASK,
        TaskStatus::Waiting,
    );
    let newer = team_of(
        "team-20261130-130000-bbbb",
        "2026-11-30T13:00:00Z",
        "task-20261130-130000-bbbb",
        TaskStatus::Waiting,
    );
    let html = render(&[facts(&older), facts(&newer)], &[], Zone::Utc, None).into_string();
    let newer_at = html
        .find("data-team=\"team-20261130-130000-bbbb\"")
        .expect("newer team shown");
    let older_at = html
        .find("data-team=\"team-20261130-120000-aaaa\"")
        .expect("older team shown");
    assert!(newer_at < older_at, "{html}");
}

#[test]
fn open_rounds_are_listed_oldest_first_by_when_they_opened() {
    let mut team = team(MergeMode::NoMerge, TaskStatus::Running);
    // The earlier round has the larger ID: an order by ID would list it last.
    team.open_round(
        "round-20261130-120000-bbbb".parse().expect("round id"),
        Some("1.1".parse().expect("item id")),
        at("2026-11-30T12:00:01Z"),
    )
    .expect("earlier round opens");
    team.open_round(
        "round-20261130-120000-aaaa".parse().expect("round id"),
        Some("1.2".parse().expect("item id")),
        at("2026-11-30T12:00:02Z"),
    )
    .expect("later round opens");
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    let earlier = html.find("round-20261130-120000-bbbb").expect("earlier round shown");
    let later = html.find("round-20261130-120000-aaaa").expect("later round shown");
    assert!(earlier < later, "{html}");
}

#[test]
fn a_pull_request_links_to_github_when_the_origin_is_known() {
    let mut team = team(MergeMode::NoMerge, TaskStatus::Running);
    team.open_round(
        ROUND.parse().expect("round id"),
        Some("1.1".parse().expect("item id")),
        at("2026-11-30T12:00:01Z"),
    )
    .expect("round opens");
    put_in_review(&mut team, "1.1", 7);
    let facts = TeamFacts {
        team: &team,
        repo: Some("example/project".parse().expect("repository slug")),
        drafts: BTreeMap::new(),
    };
    let html = render(&[facts], &[], Zone::Utc, None).into_string();
    assert!(
        html.contains("<a href=\"https://github.com/example/project/pull/7\">PR #7</a>, in review"),
        "{html}"
    );
}

#[test]
fn an_item_in_a_fix_pass_says_fixing() {
    let mut team = team(MergeMode::NoMerge, TaskStatus::Running);
    team.open_round(
        ROUND.parse().expect("round id"),
        Some("1.1".parse().expect("item id")),
        at("2026-11-30T12:00:01Z"),
    )
    .expect("round opens");
    start_item(&mut team, "1.1");
    team.item_mut("1.1".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::InReview {
            pr: pull_request(7),
            reviews: vec![review("inv-1", ReviewVerdict::RequestChanges)],
        })
        .expect("item goes to review");
    team.item_mut("1.1".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::Fixing {
            assignee: "codex-1".parse().expect("agent name"),
            branch: "feature".parse().expect("branch"),
            pr: pull_request(7),
        })
        .expect("item goes to a fix pass");
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("PR #7, fixing"), "{html}");
}

#[test]
fn a_round_of_the_whole_task_list_says_so() {
    let mut team = team_with(LIST_NO_ITEMS, MergeMode::NoMerge, TaskStatus::Running);
    team.open_round(ROUND.parse().expect("round id"), None, at("2026-11-30T12:00:01Z"))
        .expect("round opens");
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("<td>whole task list</td>"), "{html}");
    assert!(html.contains("only local"), "{html}");
}

#[test]
fn each_count_is_the_number_of_items_in_its_own_state() {
    let mut team = team_with(LIST_FOUR, MergeMode::NoMerge, TaskStatus::Running);
    put_in_review(&mut team, "1.1", 7);
    put_in_review(&mut team, "1.2", 8);
    start_item(&mut team, "1.3");
    team.item_mut("1.3".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::InReview {
            pr: pull_request(9),
            reviews: vec![review("inv-1", ReviewVerdict::Approve)],
        })
        .expect("item goes to review");
    team.item_mut("1.3".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::Approved {
            pr: pull_request(9),
            reviews: vec![review("inv-1", ReviewVerdict::Approve)],
        })
        .expect("item is approved");
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    // Pending 1, in progress 0, in review 2, approved 1, done 0.
    assert!(
        html.contains(
            "<td class=\"num\">1</td><td class=\"num\">0</td><td class=\"num\">2</td><td class=\"num\">1</td><td class=\"num\">0</td>"
        ),
        "{html}"
    );
}

#[test]
fn a_merged_item_counts_as_done() {
    let mut team = team_with(LIST_FOUR, MergeMode::NoMerge, TaskStatus::Running);
    start_item(&mut team, "1.1");
    let approval = vec![review("inv-1", ReviewVerdict::Approve)];
    team.item_mut("1.1".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::InReview {
            pr: pull_request(7),
            reviews: approval.clone(),
        })
        .expect("item goes to review");
    team.item_mut("1.1".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::Approved {
            pr: pull_request(7),
            reviews: approval,
        })
        .expect("item is approved");
    team.item_mut("1.1".parse().expect("item id"))
        .expect("listed item")
        .advance(ItemPhase::Done {
            completion: Completion::Merged {
                pr: pull_request(7),
                at: at("2026-11-30T12:05:00Z"),
                merged_head: None,
                merge_commit: None,
            },
        })
        .expect("item is done");
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    // Pending 3, in progress 0, in review 0, approved 0, done 1.
    assert!(
        html.contains(
            "<td class=\"num\">3</td><td class=\"num\">0</td><td class=\"num\">0</td><td class=\"num\">0</td><td class=\"num\">1</td>"
        ),
        "{html}"
    );
}

#[test]
fn every_member_of_a_crew_is_a_task_row() {
    let lead = Member::new(
        TASK.parse().expect("task id"),
        Participant::Normal("codex-1".parse().expect("agent name")),
    );
    let mut crew = Crew::solo(lead).expect("solo crew");
    let second = Member::new(
        "task-20261130-120000-bbbb".parse().expect("task id"),
        Participant::Normal("codex-2".parse().expect("agent name")),
    );
    crew.add_member(second).expect("member joins the crew");
    let team = Team::new(
        TEAM.parse().expect("team id"),
        "example".parse().expect("repository"),
        at("2026-11-30T12:00:00Z"),
        MergeMode::NoMerge,
        TaskListText::new(LIST.into()).expect("task list"),
        crew,
    );
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("href=\"/task/task-20261130-120000-aaaa\""), "{html}");
    assert!(html.contains("href=\"/task/task-20261130-120000-bbbb\""), "{html}");
    assert!(html.contains("href=\"/model/codex-2\""), "{html}");
}

#[test]
fn a_waiting_task_shows_no_current_call_even_when_a_row_exists() {
    let waiting = team(MergeMode::NoMerge, TaskStatus::Waiting);
    let html = render(
        &[facts(&waiting)],
        &[row(Some(command("make gate".to_owned())))],
        Zone::Utc,
        None,
    )
    .into_string();
    assert!(!html.contains("make gate"), "{html}");
    assert!(html.contains("<td class=\"doing\"></td>"), "{html}");
}

#[test]
fn a_blank_other_call_shows_an_empty_text() {
    let team = team(MergeMode::NoMerge, TaskStatus::Running);
    let doing = Doing {
        at: at("2026-11-30T12:02:00Z"),
        what: What::Other(String::new()),
    };
    let html = render(&[facts(&team)], &[row(Some(doing))], Zone::Utc, None).into_string();
    assert!(html.contains("<span data-doing></span>"), "{html}");
}

#[test]
fn an_other_call_shows_its_text_in_the_cell() {
    let team = team(MergeMode::NoMerge, TaskStatus::Running);
    let doing = Doing {
        at: at("2026-11-30T12:02:00Z"),
        what: What::Other("reading the plan".to_owned()),
    };
    let html = render(&[facts(&team)], &[row(Some(doing))], Zone::Utc, None).into_string();
    assert!(html.contains("<span data-doing>reading the plan</span>"), "{html}");
}

#[test]
fn a_command_of_exactly_50_characters_is_shown_whole_and_51_is_cut() {
    let team = team(MergeMode::NoMerge, TaskStatus::Running);
    let fifty = "y".repeat(50);
    let html = render(&[facts(&team)], &[row(Some(command(fifty.clone())))], Zone::Utc, None).into_string();
    assert!(
        html.contains(&format!("<code class=\"command\">{fifty}</code>")),
        "{html}"
    );
    let fifty_one = "z".repeat(51);
    let html = render(&[facts(&team)], &[row(Some(command(fifty_one)))], Zone::Utc, None).into_string();
    assert!(
        html.contains(&format!("<code class=\"command\">{}…</code>", "z".repeat(49))),
        "{html}"
    );
}

/// A member of `task` for `agent` whose run `run` started at `started` and ended at `ended`, if it did; the member
/// then has `status`.
fn member_with_run(
    task: &str,
    agent: &str,
    run: &str,
    started: &str,
    ended: Option<&str>,
    status: TaskStatus,
) -> Member {
    let mut member = Member::new(
        task.parse().expect("task id"),
        Participant::Normal(agent.parse().expect("agent name")),
    );
    member.transition(TaskStatus::Running).expect("first run");
    member
        .begin_run(run.parse().expect("run id"), at(started), None)
        .expect("the run starts");
    if let Some(ended) = ended {
        member
            .end_run(at(ended), agent_core::state::RunEnd::Stopped)
            .expect("the run ends");
    }
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    member
}

#[test]
fn tasks_are_listed_running_first_then_by_the_end_of_their_last_run() {
    let lead = member_with_run(
        TASK,
        "codex-1",
        "run-20261130-120001-aaaa",
        "2026-12-08T10:00:00Z",
        Some("2026-12-08T12:00:00Z"),
        TaskStatus::Waiting,
    );
    let mut crew = Crew::solo(lead).expect("solo crew");
    let running = member_with_run(
        "task-20261130-120000-bbbb",
        "codex-2",
        "run-20261130-120001-bbbb",
        "2026-12-08T09:00:00Z",
        None,
        TaskStatus::Running,
    );
    let ended = member_with_run(
        "task-20261130-120000-cccc",
        "codex-3",
        "run-20261130-120001-cccc",
        "2026-12-08T08:00:00Z",
        Some("2026-12-08T11:00:00Z"),
        TaskStatus::Done,
    );
    let never = Member::new(
        "task-20261130-120000-dddd".parse().expect("task id"),
        Participant::Normal("codex-4".parse().expect("agent name")),
    );
    crew.add_member(running).expect("member joins the crew");
    crew.add_member(ended).expect("member joins the crew");
    crew.add_member(never).expect("member joins the crew");
    let team = Team::new(
        TEAM.parse().expect("team id"),
        "example".parse().expect("repository"),
        at("2026-11-30T12:00:00Z"),
        MergeMode::NoMerge,
        TaskListText::new(LIST.into()).expect("task list"),
        crew,
    );
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    let order = [
        "task-20261130-120000-bbbb",
        TASK,
        "task-20261130-120000-cccc",
        "task-20261130-120000-dddd",
    ];
    let tasks = html.split_once("class=\"team-tasks\"").expect("task table shown").1;
    let positions: Vec<usize> = order
        .iter()
        .map(|task| tasks.find(&format!("href=\"/task/{task}\"")).expect("task row shown"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{html}");
}

#[test]
fn every_task_row_carries_its_role_in_data_role() {
    let team = team(MergeMode::NoMerge, TaskStatus::Waiting);
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(html.contains("<tr data-role=\"solo\"><td>"), "{html}");
}

/// A member of `task` for `participant` whose one run `run` started at `started` and ended at `ended`, if it did; the
/// member then has `status`.
fn person_with_run(
    participant: Participant,
    task: &str,
    run: &str,
    started: &str,
    ended: Option<&str>,
    status: TaskStatus,
) -> Member {
    let mut member = Member::new(task.parse().expect("task id"), participant);
    member.transition(TaskStatus::Running).expect("first run");
    member
        .begin_run(run.parse().expect("run id"), at(started), None)
        .expect("the run starts");
    if let Some(ended) = ended {
        member
            .end_run(at(ended), agent_core::state::RunEnd::Stopped)
            .expect("the run ends");
    }
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    member
}

/// A team in a state whose crew is a waiting coordinator, a member that ended at 11:00, a member that never ran and a
/// running worker, and whose investigator reviewer ended at 11:30, after that member.
fn team_with_every_kind_of_person() -> (State, TeamId) {
    use agent_core::state::TeamMembers;
    let coordinator = person_with_run(
        Participant::Normal("codex-1".parse().expect("agent name")),
        "task-20261130-120000-aaa1",
        "run-20261130-120001-aaa1",
        "2026-12-08T10:00:00Z",
        Some("2026-12-08T12:00:00Z"),
        TaskStatus::Waiting,
    );
    let member = person_with_run(
        Participant::Normal("codex-2".parse().expect("agent name")),
        "task-20261130-120000-bbb2",
        "run-20261130-120001-bbb2",
        "2026-12-08T08:00:00Z",
        Some("2026-12-08T11:00:00Z"),
        TaskStatus::Done,
    );
    let never = Member::new(
        "task-20261130-120000-ccc3".parse().expect("task id"),
        Participant::Normal("codex-3".parse().expect("agent name")),
    );
    let worker = person_with_run(
        Participant::Worker("codex-w".parse().expect("agent name")),
        "task-20261130-120000-ddd4",
        "run-20261130-120001-ddd4",
        "2026-12-08T09:00:00Z",
        None,
        TaskStatus::Running,
    );
    let crew = Crew::team(TeamMembers {
        coordinator,
        members: vec![member, never],
        workers: vec![worker],
    })
    .expect("crew");
    let team = Team::new(
        TEAM.parse().expect("team id"),
        "example".parse().expect("repository"),
        at("2026-11-30T12:00:00Z"),
        MergeMode::NoMerge,
        TaskListText::new(LIST.into()).expect("task list"),
        crew,
    );
    let id = team.id().clone();
    let mut state = State::new();
    state.insert_team(team).expect("team inserted");
    let reviewer = person_with_run(
        Participant::Investigator("inv-codex".parse().expect("investigator name")),
        "task-20261130-120000-eee5",
        "run-20261130-120001-eee5",
        "2026-12-08T10:30:00Z",
        Some("2026-12-08T11:30:00Z"),
        TaskStatus::Done,
    );
    state.add_reviewer(&id, reviewer).expect("reviewer added");
    (state, id)
}

#[test]
fn every_kind_of_person_is_listed_in_the_order_of_its_task_and_carries_its_role() {
    let (state, id) = team_with_every_kind_of_person();
    let team = state.team(&id).expect("team in the state");
    let html = render(&[facts(team)], &[], Zone::Utc, None).into_string();
    let order = [
        "task-20261130-120000-ddd4",
        "task-20261130-120000-aaa1",
        "task-20261130-120000-eee5",
        "task-20261130-120000-bbb2",
        "task-20261130-120000-ccc3",
    ];
    let tasks = html.split_once("class=\"team-tasks\"").expect("task table shown").1;
    let positions: Vec<usize> = order
        .iter()
        .map(|task| tasks.find(&format!("href=\"/task/{task}\"")).expect("task row shown"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{html}");
    assert!(
        tasks.contains("<tr data-role=\"worker\"><td><a href=\"/task/task-20261130-120000-ddd4\">"),
        "{html}"
    );
    assert!(
        tasks.contains("<tr data-role=\"reviewer\"><td><a href=\"/task/task-20261130-120000-eee5\">"),
        "{html}"
    );
}

/// A solo team whose member is in `status` with `idle` recorded.
fn team_with_idle(status: TaskStatus, idle: Option<agent_core::state::IdleCause>) -> Team {
    let mut member = Member::new(
        TASK.parse().expect("task id"),
        Participant::Normal("codex-1".parse().expect("agent name")),
    );
    member.transition(TaskStatus::Running).expect("first run");
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    member.set_idle(idle);
    Team::new(
        TEAM.parse().expect("team id"),
        "example".parse().expect("repository"),
        at("2026-11-30T12:00:00Z"),
        MergeMode::NoMerge,
        TaskListText::new(LIST.into()).expect("task list"),
        Crew::solo(member).expect("solo crew"),
    )
}

#[test]
fn a_stopped_member_with_idle_cause_shows_its_why_span() {
    use agent_core::state::{IdleCause, StopCause};

    let team = team_with_idle(TaskStatus::Stopped, Some(IdleCause::Stopped(StopCause::OutsideRound)));
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(
        html.contains(
            "<span class=\"state\" data-state-word=\"stopped\">stopped</span> <span class=\"why\">(by the harness: outside an open round)</span>"
        ),
        "{html}"
    );
}

#[test]
fn a_waiting_member_with_idle_cause_shows_its_why_span() {
    use agent_core::state::IdleCause;

    let team = team_with_idle(TaskStatus::Waiting, Some(IdleCause::Sleeping));
    let html = render(&[facts(&team)], &[], Zone::Utc, None).into_string();
    assert!(
        html.contains(
            "<span class=\"state\" data-state-word=\"waiting\">waiting</span> <span class=\"why\">(its run slept: for messages or a worker)</span>"
        ),
        "{html}"
    );
}

#[test]
fn a_member_without_idle_cause_shows_no_why_span() {
    let stopped = team_with_idle(TaskStatus::Stopped, None);
    let html = render(&[facts(&stopped)], &[], Zone::Utc, None).into_string();
    assert!(
        html.contains("<span class=\"state\" data-state-word=\"stopped\">stopped</span></td>"),
        "{html}"
    );
    assert!(!html.contains("class=\"why\""), "{html}");

    let waiting = team_with_idle(TaskStatus::Waiting, None);
    let html = render(&[facts(&waiting)], &[], Zone::Utc, None).into_string();
    assert!(
        html.contains("<span class=\"state\" data-state-word=\"waiting\">waiting</span></td>"),
        "{html}"
    );
    assert!(!html.contains("class=\"why\""), "{html}");
}

#[test]
fn app_css_styles_the_why_span_as_secondary_text() {
    let css = include_str!("../../static/app.css");
    assert!(css.contains(".why { color: var(--level-debug); }"), "{css}");
}

#[tokio::test]
async fn completed_recent_worker_keeps_step_and_unrated_or_used_verdict_in_both_tables() {
    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let home = agent_runtime::store::Home::new(&root);
    let bus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pool-bus.sh");
    std::fs::write(directory.path().join("agents.toml"), format!(
        "[binaries]\nagentbus = \"{}\"\n[agents.codex-1]\ncli = \"codex\"\n[agents.pool-qwen]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex-1\"]\nworkers = [\"pool-qwen\"]\n", bus.display()
    )).unwrap();
    let team = team(MergeMode::NoMerge, TaskStatus::Running);
    let worker = WorkerTask {
        task: "task-20261130-120000-bbbb".parse().unwrap(),
        agent: "pool-qwen".parse().unwrap(),
        team: TEAM.parse().unwrap(),
        started: at("2026-11-30T12:00:00Z"),
        ended: Some(at("2026-11-30T12:10:00Z")),
        outcome: Some(agent_core::status::RunOutcome::Done),
    };
    std::fs::create_dir(directory.path().join("bus")).unwrap();
    for (verdict, expected) in [(None, "not rated yet"), (Some("used"), "used")] {
        std::fs::write(directory.path().join("bus/state.json"), serde_json::to_vec(&serde_json::json!({"helpers": {"7": {
            "id": 7, "from": "codex-1", "from_task": TASK, "repo": "example", "branch": "agents/member/work",
            "status": "done", "worker": "pool-qwen", "helper_task": worker.task.as_str(), "step": "1.1", "request": "Implement", "verdict": verdict
        }}})).unwrap()).unwrap();
        let pool = crate::pool::View::load(&home).await;
        let now = Some(at("2026-11-30T13:00:00Z"));
        let workers = Ok(vec![worker.clone()]);
        let tables = [
            render_with_records(&[facts(&team)], &[], &workers, Zone::Utc, now, &pool),
            crate::pool_runs::block(workers.as_deref(), Zone::Utc, now, &pool),
        ];
        for table in tables {
            let body = table.into_string();
            let row = body
                .split("<tr data-role=\"worker\">")
                .nth(1)
                .unwrap()
                .split("</tr>")
                .next()
                .unwrap();
            assert!(row.contains("step 1.1"), "{row}");
            assert!(row.contains(expected), "{row}");
            assert!(row.contains(">done</span>"), "{row}");
        }
    }
}
