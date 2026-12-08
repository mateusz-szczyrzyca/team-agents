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
use agent_core::state::{
    Crew, ItemPhase, Member, MergeMode, Participant, PrNumber, PullRequest, RoundEnd, TaskListText,
};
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
fn command(text: String) -> Option<Doing> {
    Some(Doing {
        at: at("2026-11-30T12:02:00Z"),
        what: What::Command(text),
    })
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
    let html = render(&[facts(&team)], &[row(command(whole.clone()))], Zone::Utc, None).into_string();
    assert!(html.contains(&format!("<code class=\"command\">{whole}</code>")));

    let long = "x".repeat(80);
    let html = render(&[facts(&team)], &[row(command(long.clone()))], Zone::Utc, None).into_string();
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
