//! Tests of the task page's facts: the diff and GitHub links of the Branch fact and the size of the worktree.

use super::*;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, Cut, RunStart, RunWhy, SequencedRecord};
use agent_core::ids::{BranchName, RunId, TeamId};
use agent_core::kinds::{CliKind, Tier};

/// The task id of the coordinator of the fixture team.
const TASK_ID: &str = "task-20261111-193001-k3x9";

/// An [`AbsolutePath`] that names no directory.
fn missing_worktree() -> AbsolutePath {
    AbsolutePath::from_str("/tmp/no-such-worktree-directory-for-testing").expect("a valid absolute path")
}

/// A [`RunStart`] for `task`, in `worktree`, on `branch`.
fn run_start(task: TaskId, worktree: AbsolutePath, branch: &str) -> RunStart {
    RunStart {
        run: RunId::from_str("run-20261111-193000-c001").expect("a run id"),
        team: TeamId::from_str("team-20261111-193000-a1b2").expect("a team id"),
        task,
        at: "2026-11-11T19:30:00Z".parse().expect("a timestamp"),
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Member,
        rounds: Vec::new(),
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree,
        branch: BranchName::from_str(branch).expect("a branch name"),
        session: None,
    }
}

/// A [`SequencedRecord`] holding a [`Record::Run`] with `run`.
fn sequenced(run: RunStart) -> SequencedRecord {
    SequencedRecord {
        sequence: 1,
        at: run.at,
        team: run.team.clone(),
        rounds: run.rounds.clone(),
        record: agent_core::history::Record::Run(Box::new(run)),
        cut: Cut::default(),
    }
}

/// A [`TaskHistory`] with `newest` as its newest record and no page.
fn history(newest: Option<SequencedRecord>) -> TaskHistory {
    TaskHistory {
        page: Vec::new(),
        newest,
    }
}

/// The page of `task` of the fixture state, with `github_link`; the worktree of its newest run is on disk when its
/// directory exists, as the route finds out.
fn page(state: &State, task: &TaskId, history: &TaskHistory, github_link: Option<&str>) -> String {
    let on_disk = history
        .newest
        .as_ref()
        .and_then(run_start_of)
        .is_some_and(|run| run.worktree.as_path().is_dir());
    let worktree = WorktreeFacts {
        github_link,
        size: &WorktreeSize::NotRun,
        on_disk,
    };
    task_markup(state, task, Zone::Utc, None, history, None, worktree)
        .expect("task found in state")
        .to_string()
}

/// The fixture state with its teams, with the schema version updated to the current one.
fn fixture_state() -> State {
    let json = include_str!("../../tests/fixtures/state-teams.json");
    // The fixture was written for an older schema; update its version to the
    // one this build reads.
    let adjusted = json.replace(
        "\"schema_version\": 12",
        &format!("\"schema_version\": {}", agent_core::state::SCHEMA_VERSION),
    );
    serde_json::from_str(&adjusted).expect("valid fixture state")
}

#[test]
fn branch_has_diff_link_when_worktree_is_on_disk() {
    // Keep the temp dir alive so that is_dir() finds it.
    let temp = tempfile::TempDir::new().expect("temp dir");
    let worktree = AbsolutePath::from_str(temp.path().to_str().expect("UTF-8")).expect("a valid absolute path");
    let state = fixture_state();
    let task = TaskId::from_str(TASK_ID).expect("a task id");
    let run = run_start(task.clone(), worktree, "agents/codex-1/task-1");
    let history = history(Some(sequenced(run)));

    let body = page(&state, &task, &history, None);

    let needle = "href=\"/diff/";
    assert!(
        body.contains(needle),
        "diff link expected in task page when worktree is on disk: {body}"
    );
    assert!(
        body.contains("diff to main"),
        "diff link text expected in task page when worktree is on disk: {body}"
    );
}

#[test]
fn the_diff_link_names_the_task_in_full() {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let worktree = AbsolutePath::from_str(temp.path().to_str().expect("UTF-8")).expect("a valid absolute path");
    let state = fixture_state();
    let task = TaskId::from_str(TASK_ID).expect("a task id");
    let run = run_start(task.clone(), worktree, "agents/codex-1/task-1");
    let history = history(Some(sequenced(run)));

    let body = page(&state, &task, &history, None);

    let needle = format!(" <a href=\"/diff/{TASK_ID}\">diff to main</a>");
    assert!(
        body.contains(&needle),
        "diff link expected in task page when worktree is on disk: {body}"
    );
}

#[test]
fn branch_has_no_diff_link_when_worktree_was_deleted() {
    let worktree = missing_worktree();
    let state = fixture_state();
    let task = TaskId::from_str(TASK_ID).expect("a task id");
    let run = run_start(task.clone(), worktree, "agents/codex-1/task-1");
    let history = history(Some(sequenced(run)));

    let body = page(&state, &task, &history, None);

    assert!(
        !body.contains("href=\"/diff/"),
        "no diff link expected when worktree was deleted: {body}"
    );
    assert!(
        !body.contains("diff to main"),
        "no diff link text expected when worktree was deleted: {body}"
    );
}

#[test]
fn branch_has_github_link_when_origin_has_it() {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let worktree = AbsolutePath::from_str(temp.path().to_str().expect("UTF-8")).expect("a valid absolute path");
    let state = fixture_state();
    let task = TaskId::from_str(TASK_ID).expect("a task id");
    let run = run_start(task.clone(), worktree, "agents/codex-1/task-1");
    let history = history(Some(sequenced(run)));
    let compare = "https://github.com/octo/widgets/compare/main...agents/codex-1/task-1";

    let body = page(&state, &task, &history, Some(compare));

    assert!(
        body.contains(&format!("href=\"{compare}\"")),
        "GitHub link expected in task page: {body}"
    );
    assert!(
        body.contains("on GitHub"),
        "GitHub link text expected in task page: {body}"
    );
}

#[test]
fn branch_has_no_extra_links_when_task_never_ran() {
    let state = fixture_state();
    let task = TaskId::from_str(TASK_ID).expect("a task id");
    let history = history(None);

    let body = page(&state, &task, &history, None);

    assert!(
        !body.contains("href=\"/diff/"),
        "no diff link expected when task never ran: {body}"
    );
    assert!(
        !body.contains("on GitHub"),
        "no GitHub link expected when task never ran: {body}"
    );
}

/// The Worktree size row of the page of the fixture task for a size that is `size`.
fn size_row(size: &WorktreeSize) -> String {
    let state = fixture_state();
    let task = TaskId::from_str(TASK_ID).expect("a task id");
    let worktree = WorktreeFacts {
        github_link: None,
        size,
        on_disk: false,
    };
    let body = task_markup(&state, &task, Zone::Utc, None, &history(None), None, worktree)
        .expect("task found in state")
        .to_string();
    let (_, after) = body.split_once("<dt>Worktree size</dt><dd>").expect("the size row");
    after.split_once("</dd>").expect("the end of the row").0.to_owned()
}

#[test]
fn the_size_row_says_none_when_the_task_has_not_run() {
    assert_eq!(size_row(&WorktreeSize::NotRun), "none");
}

#[test]
fn the_size_row_says_when_the_worktree_is_not_on_disk() {
    assert_eq!(
        size_row(&WorktreeSize::NotOnDisk),
        "<span class=\"size\">(not on disk)</span>"
    );
}

#[test]
fn the_size_row_says_when_the_measurement_has_not_finished() {
    assert_eq!(
        size_row(&WorktreeSize::Measuring),
        "<span class=\"size\">(measuring…)</span>"
    );
}

#[test]
fn the_size_row_says_when_the_measurement_failed() {
    assert_eq!(
        size_row(&WorktreeSize::Failed),
        "<span class=\"size\">(cannot be measured)</span>"
    );
}

#[test]
fn the_size_row_shows_the_bytes_and_the_human_size_of_a_measured_worktree() {
    assert_eq!(
        size_row(&WorktreeSize::Measured(1_258_291)),
        "<span class=\"size\" data-size-bytes=\"1258291\">(1.2 MiB)</span>"
    );
}

#[test]
fn intro_stops_before_the_first_heading() {
    let brief = "Implementation task.\n\nBaseline: main.\n\n## Facts\n- a\n";
    assert_eq!(intro(brief).trim_end(), "Implementation task.\n\nBaseline: main.");
}

#[test]
fn intro_ignores_a_heading_inside_a_fenced_block() {
    let brief = "Start.\n\n```\n## X\n```\n\nMore.\n\n## Y\nrest\n";
    assert_eq!(intro(brief).trim_end(), "Start.\n\n```\n## X\n```\n\nMore.");
}

#[test]
fn intro_is_the_whole_brief_when_it_has_no_heading() {
    let brief = "Only text.\n\nAnd more text.\n";
    assert_eq!(intro(brief), brief);
}

#[test]
fn intro_of_a_brief_that_starts_with_a_heading_is_empty() {
    assert_eq!(intro("# Title\ntext\n"), "");
}

#[test]
fn intro_treats_any_heading_level_as_the_end() {
    assert_eq!(intro("a\n#### deep\nb\n").trim_end(), "a");
}

#[test]
fn intro_keeps_text_after_a_fence_that_closes_and_ends_at_the_next_heading() {
    let brief = "```\n# in\n```\nafter\n# out\n";
    assert_eq!(intro(brief).trim_end(), "```\n# in\n```\nafter");
}

#[test]
fn intro_keeps_non_ascii_text_whole() {
    let brief = "Zażółć gęślą jaźń.\n\n## Nagłówek\n";
    assert_eq!(intro(brief).trim_end(), "Zażółć gęślą jaźń.");
}

/// The HTML `paragraphs` writes for `text`.
fn rendered(text: &str) -> String {
    let mut html = crate::html::Html::new();
    paragraphs(&mut html, text);
    html.finish().to_string()
}

#[test]
fn a_fence_in_a_paragraph_stays_plain_text_and_makes_no_code() {
    let html = rendered("Start.\n```\n## X\n```\nEnd.");
    assert!(html.contains("```"), "the fence is kept as text: {html}");
    assert!(!html.contains("<code></code>"), "no empty code element: {html}");
    assert!(!html.contains("<code>"), "no code element from a fence: {html}");
}

#[test]
fn a_double_backtick_is_plain_text_and_a_single_pair_is_code() {
    let html = rendered("a ``b`` and `make gate` and `open");
    assert_eq!(html, "<p>a ``b`` and <code>make gate</code> and `open</p>");
}
