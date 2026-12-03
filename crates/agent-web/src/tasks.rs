//! The pages of the tasks: the list `/tasks` of the tasks of the open teams and one task `/task/<id>`. Read-only; every
//! value goes through the escaping builder of this crate.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Instant;

use agent_core::decide::shift::worked_secs;
use agent_core::history::{Record, RunStart, SequencedRecord};
use agent_core::ids::TaskId;
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::plan::{Plan, StepState};
use agent_core::state::{Member, State, TaskRef, Team, Timestamp};
use agent_runtime::history::{ReadError, Reader};
use agent_runtime::run::activity::last_activity;
use agent_runtime::store::Home;

use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::state_word::state_word;
use crate::teams::rank;
use crate::when::shown;
use crate::worktrees;

/// How many run records one page of the actions of a task shows.
pub(crate) const ACTIONS_PAGE: usize = 100;

/// How many run records one query of a task page reads: a page and one more, which tells whether an older page exists.
const RECORDS_QUERY: NonZeroUsize = NonZeroUsize::MIN.saturating_add(ACTIONS_PAGE);

/// The history of one task that its page shows: the page of its run records and its newest run.
pub(crate) struct TaskHistory {
    /// The run records of the task, newest first and older than the cursor, at most [`RECORDS_QUERY`] of them.
    pub(crate) page: Vec<SequencedRecord>,
    /// The newest run record of the task, which tells its worktree and branch; `None` when the task has not run.
    pub(crate) newest: Option<SequencedRecord>,
}

/// Why the history could not be read for a task page; the text names no path.
#[derive(Debug, thiserror::Error)]
pub(crate) enum HistoryReadError {
    /// The history file exists but cannot be read.
    #[error("cannot read the history of the harness")]
    Read {
        /// What the history reader said.
        source: agent_runtime::history::ReadError,
    },
    /// The blocking task that reads the history ended without a result.
    #[error("cannot read the history of the harness")]
    Task {
        /// Why the blocking task ended.
        source: tokio::task::JoinError,
    },
}

/// One task of the list: its team, its role and its member.
struct ListedTask<'a> {
    /// The team the task is in.
    team: &'a Team,
    /// The role of the member in the team.
    role: Role,
    /// The member who works in the task.
    member: &'a Member,
}

/// The tasks of the teams that are not closed, in the order of the team and the roster; the list sorts them.
fn listed(state: &State) -> Vec<ListedTask<'_>> {
    let mut tasks: Vec<ListedTask<'_>> = Vec::new();
    for team in state.teams().iter().filter(|team| !is_closed(team)) {
        for (role, member) in team.crew().roster() {
            tasks.push(ListedTask { team, role, member });
        }
        for member in team.reviewers() {
            // A reviewer's role is its explicit role; one without it is a reviewer.
            tasks.push(ListedTask {
                team,
                role: member.role().unwrap_or(Role::Reviewer),
                member,
            });
        }
    }
    tasks
}

/// When the output of a task's runs last changed, as the list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    /// The output of the task's runs last changed at this moment.
    Changed(Timestamp),
    /// No run of the task has written output yet.
    NoOutput,
    /// The output cannot be read, or its time is outside the years the state holds; the page says so and does not
    /// name the path, which an error of the reading would carry.
    Unknown,
}

/// The last activity of `task`, read from the output files of its runs.
fn activity_of(home: &Home, task: &TaskId) -> Activity {
    match last_activity(home, task) {
        Ok(Some(changed)) => match Timestamp::from_utc(time::UtcDateTime::from(changed)) {
            Ok(at) => Activity::Changed(at),
            // The state cannot hold a time outside the years 0 to 9999: the list says unknown rather than guess.
            Err(_) => Activity::Unknown,
        },
        Ok(None) => Activity::NoOutput,
        // The page is not failed by one task's output: its activity is unknown, and the error text is kept off the page.
        Err(_) => Activity::Unknown,
    }
}

/// The last activity of every task of the list, read on a blocking thread: the output files are read from the disk.
/// A task missing from the map, or a blocking thread that ended without a result, shows its activity as unknown.
pub(crate) async fn task_activity(home: &Home, state: &State) -> BTreeMap<TaskId, Activity> {
    let tasks: Vec<TaskId> = listed(state)
        .into_iter()
        .map(|listed| listed.member.task().clone())
        .collect();
    let home = home.clone();
    let read = tokio::task::spawn_blocking(move || {
        tasks
            .into_iter()
            .map(|task| {
                let activity = activity_of(&home, &task);
                (task, activity)
            })
            .collect::<BTreeMap<TaskId, Activity>>()
    })
    .await;
    // A thread that ended without a result leaves the map empty: every task then shows its activity as unknown.
    read.unwrap_or_default()
}

/// The time an activity sorts by: the moment of a change, and none for a task with no change to tell.
fn sort_time(activity: Activity) -> Option<Timestamp> {
    match activity {
        Activity::Changed(at) => Some(at),
        Activity::NoOutput | Activity::Unknown => None,
    }
}

/// The list of the tasks of the teams that are not closed, one row each. Active tasks come first, the newest output
/// first inside each group; `activity` gives each task's last activity.
pub(crate) fn tasks_markup(
    state: &State,
    zone: Zone,
    now: Option<Timestamp>,
    activity: &BTreeMap<TaskId, Activity>,
) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>Tasks</h1>");
    let mut tasks = listed(state);
    if tasks.is_empty() {
        html.raw("<p data-empty=\"tasks\">No open task.</p>");
        return html.finish();
    }
    tasks.sort_by_key(|listed| {
        let last = activity_of_task(activity, listed.member.task());
        (rank(listed.member.status()), Reverse(sort_time(last)))
    });
    html.raw("<table id=\"task-list\"><thead><tr><th>Task</th><th>Agent</th><th>Role</th><th>State</th><th>Last activity</th><th>Team</th></tr></thead><tbody>");
    for listed in &tasks {
        let last = activity_of_task(activity, listed.member.task());
        task_row(&mut html, listed, last, zone, now);
    }
    html.raw("</tbody></table>");
    html.finish()
}

/// The activity of `task` in the map; a task the map does not name is unknown.
fn activity_of_task(activity: &BTreeMap<TaskId, Activity>, task: &TaskId) -> Activity {
    activity.get(task).copied().unwrap_or(Activity::Unknown)
}

/// Writes the row of one task in the list, with its last activity `last`.
fn task_row(html: &mut Html, listed: &ListedTask<'_>, last: Activity, zone: Zone, now: Option<Timestamp>) {
    let task = listed.member.task();
    html.raw("<tr data-task=\"")
        .attr(task.as_str())
        .raw("\" data-state=\"")
        .attr(listed.member.status().as_str())
        .raw("\"><td data-label=\"Task\"><a href=\"/task/")
        .attr(task.as_str())
        .raw("\">")
        .text(task.as_str())
        .raw("</a></td><td data-label=\"Agent\"><a href=\"/model/")
        .attr(listed.member.agent().name())
        .raw("\">")
        .text(listed.member.agent().name())
        .raw("</a></td><td data-label=\"Role\">")
        .text(listed.role.as_str())
        .raw("</td><td data-label=\"State\">");
    state_word(html, listed.member.status().as_str());
    html.raw("</td><td data-label=\"Last activity\">");
    match last {
        Activity::Changed(at) => {
            html.text(&shown(zone, at, now));
        }
        Activity::NoOutput => {
            html.raw("none");
        }
        Activity::Unknown => {
            html.raw("unknown");
        }
    }
    html.raw("</td><td data-label=\"Team\"><a href=\"/team/")
        .attr(listed.team.id().as_str())
        .raw("\">")
        .text(listed.team.id().as_str())
        .raw("</a></td></tr>");
}

/// What the page of a task shows about its worktree and branch beyond what the history tells.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WorktreeFacts<'a> {
    /// The GitHub comparison of the branch with `main`, when origin has the branch.
    pub(crate) github_link: Option<&'a str>,
    /// What the size of the worktree is, as the cache holds it.
    pub(crate) size: &'a WorktreeSize,
}

/// The page of one task, or `None` when the state has no task with that ID. `history` is what the history gave for the
/// task; `plan` is the task's plan when its file can be read; `worktree` says what is known of its worktree and branch.
pub(crate) fn task_markup(
    state: &State,
    task: &TaskId,
    zone: Zone,
    now: Option<Timestamp>,
    history: &TaskHistory,
    plan: Option<&Plan>,
    worktree: WorktreeFacts<'_>,
) -> Option<Markup> {
    let found = state.find_task(task)?;
    let mut html = Html::new();
    html.raw("<h1>Task ").text(task.as_str()).raw("</h1>");
    about(&mut html, &found);
    facts(
        &mut html,
        state,
        &found,
        history.newest.as_ref().and_then(run_start_of),
        now,
        worktree,
    );
    if let Some(plan) = plan {
        plan_steps(&mut html, plan);
    }
    questions(&mut html, found.member, zone, now);
    actions(&mut html, &history.page, task, zone, now);
    Some(html.finish())
}

/// The text of the state of a plan step, as the page's `data-state` names it.
const fn step_state_name(state: StepState) -> &'static str {
    match state {
        StepState::Todo => "todo",
        StepState::InHand => "in-hand",
        StepState::Done => "done",
        StepState::GivenUp => "given-up",
    }
}

/// Writes every step of the plan in its order, each with its state; the first step that is not done yet is the current
/// one and carries `aria-current`.
fn plan_steps(html: &mut Html, plan: &Plan) {
    html.raw("<section id=\"task-plan\"><ol>");
    let mut current_written = false;
    for step in plan.steps() {
        let current = !current_written && matches!(step.state(), StepState::Todo | StepState::InHand);
        current_written |= current;
        html.raw("<li data-step=\"")
            .attr(&step.id().to_string())
            .raw("\" data-state=\"")
            .raw(step_state_name(step.state()))
            .raw(if current { "\" aria-current=\"step\">" } else { "\">" })
            .text(&format!("{} {}", step.id(), step.title()))
            .raw("</li>");
    }
    html.raw("</ol></section>");
}

/// The run a record starts, when the record is a run record; any other record is not a run.
pub(crate) fn run_start_of(record: &SequencedRecord) -> Option<&RunStart> {
    match &record.record {
        Record::Run(run) => Some(run.as_ref()),
        Record::Team(_)
        | Record::Round(_)
        | Record::Launch(_)
        | Record::Step(_)
        | Record::RunEnd(_)
        | Record::Changes(_)
        | Record::Snapshot(_)
        | Record::Session(_)
        | Record::Event(_) => None,
    }
}

/// What the Worktree fact of a task page says about the size of the worktree of the newest run.
#[derive(Debug, Clone)]
pub(crate) enum WorktreeSize {
    /// The task has not run, so it has no worktree and the fact shows `none`.
    NotRun,
    /// The directory of the worktree is not on disk any more.
    NotOnDisk,
    /// The directory is on disk and its first measurement has not finished yet.
    Measuring,
    /// The last finished measurement found this many bytes.
    Measured(u64),
    /// The last measurement failed; the page says so rather than measuring for ever.
    Failed,
}

/// The size of the worktree of the newest run of `history`, as the cache holds it. The measurement runs in the
/// background, so the answer never waits for it: the first request for a worktree answers [`WorktreeSize::Measuring`].
pub(crate) fn worktree_size(sizes: &Arc<worktrees::SizeCache>, history: &TaskHistory, now: Instant) -> WorktreeSize {
    let Some(run) = history.newest.as_ref().and_then(run_start_of) else {
        return WorktreeSize::NotRun;
    };
    let path = run.worktree.as_path();
    if !path.is_dir() {
        return WorktreeSize::NotOnDisk;
    }
    match worktrees::refresh_one(sizes, path, now) {
        None => WorktreeSize::Measuring,
        Some(worktrees::Outcome::Measured(measured)) => WorktreeSize::Measured(measured.bytes),
        Some(worktrees::Outcome::Failed(_)) => WorktreeSize::Failed,
    }
}

/// Writes the value of the Worktree size fact: the byte count in a `data-size-bytes` attribute for a measured size,
/// and the state of the measurement otherwise.
fn write_worktree_size(html: &mut Html, worktree: &WorktreeSize) {
    match worktree {
        WorktreeSize::NotRun => {
            html.raw("none");
        }
        WorktreeSize::NotOnDisk => {
            html.raw(" <span class=\"size\">(not on disk)</span>");
        }
        WorktreeSize::Measuring => {
            html.raw(" <span class=\"size\">(measuring…)</span>");
        }
        WorktreeSize::Failed => {
            html.raw(" <span class=\"size\">(cannot be measured)</span>");
        }
        WorktreeSize::Measured(bytes) => {
            html.raw(" <span class=\"size\" data-size-bytes=\"")
                .attr(&bytes.to_string())
                .raw("\">(")
                .text(&crate::info::human_size(*bytes))
                .raw(")</span>");
        }
    }
}

/// Writes the facts of a task: its agent, account, team, round, worktree, branch, shift and session. `newest` is the
/// newest run of the task, when it has run. `worktree` holds the GitHub comparison of the branch and the worktree size.
fn facts(
    html: &mut Html,
    state: &State,
    found: &TaskRef<'_>,
    newest: Option<&RunStart>,
    now: Option<Timestamp>,
    worktree: WorktreeFacts<'_>,
) {
    let member = found.member;
    let task = member.task();
    html.raw("<section id=\"task-facts\"><dl><dt>Agent</dt><dd><a href=\"/model/")
        .attr(member.agent().name())
        .raw("\">")
        .text(member.agent().name())
        .raw("</a></dd><dt>Role</dt><dd>")
        .text(found.role.as_str())
        .raw("</dd><dt>State</dt><dd>");
    state_word(html, member.status().as_str());
    html.raw("</dd><dt>Account</dt><dd>");
    match state.session_account(task) {
        Some(account) => {
            html.text(account.as_str());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Team</dt><dd><a href=\"/team/")
        .attr(found.team.id().as_str())
        .raw("\">")
        .text(found.team.id().as_str())
        .raw("</a></dd><dt>Round</dt><dd>");
    match member.runs().last().and_then(|run| run.rounds().last()) {
        Some(round) => {
            html.raw("<a href=\"/round/")
                .attr(round.as_str())
                .raw("\">")
                .text(round.as_str())
                .raw("</a>");
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Worktree</dt><dd>");
    match newest {
        Some(run) => {
            html.text(&run.worktree.as_path().display().to_string());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Branch</dt><dd>");
    match newest {
        Some(run) => {
            html.text(run.branch.as_str());
            // A worktree that exists on disk has a diff link to its task's diff page.
            if run.worktree.as_path().is_dir() {
                html.raw(" <a href=\"/diff/")
                    .attr(found.member.task().as_str())
                    .raw("\">diff to main</a>");
            }
            // When origin has the branch, a link to the comparison on GitHub.
            if let Some(url) = worktree.github_link {
                html.raw(" <a href=\"").attr(url).raw("\">on GitHub</a>");
            }
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd><dt>Worktree size</dt><dd>");
    write_worktree_size(html, worktree.size);
    html.raw("</dd><dt>Shift</dt><dd>");
    match now {
        Some(now) => {
            let minutes = worked_secs(member, now) / 60;
            html.text(&format!("{}h {:02}m", minutes / 60, minutes % 60));
        }
        None => {
            html.raw("unknown");
        }
    }
    html.raw("</dd><dt>Session</dt><dd>");
    match member.last_session() {
        Some(session) => {
            html.text(&session.to_string());
        }
        None => {
            html.raw("none");
        }
    }
    html.raw("</dd></dl></section>");
}

/// Writes the questions files of a task, oldest first, each with its number, its time and whether it is answered.
fn questions(html: &mut Html, member: &Member, zone: Zone, now: Option<Timestamp>) {
    html.raw("<section id=\"task-questions\"><ol>");
    for question in member.questions() {
        html.raw("<li data-question=\"")
            .text(&question.number().to_string())
            .raw("\" data-state=\"")
            .raw(if question.is_open() { "open" } else { "answered" })
            .raw("\">Questions ")
            .text(&question.number().to_string())
            .raw(", asked ")
            .text(&shown(zone, question.asked_at(), now))
            .raw("</li>");
    }
    html.raw("</ol></section>");
}

/// Writes the run records of `task`, newest first, a page of [`ACTIONS_PAGE`] from the record `before` (or from the
/// newest one), each with its prompt folded. The link to the next page names the oldest record of this one.
fn actions(html: &mut Html, records: &[SequencedRecord], task: &TaskId, zone: Zone, now: Option<Timestamp>) {
    let runs: Vec<(u64, &RunStart)> = records
        .iter()
        .filter_map(|record| run_start_of(record).map(|run| (record.sequence, run)))
        .collect();
    html.raw("<section id=\"actions\"><ol>");
    for (_, run) in runs.iter().take(ACTIONS_PAGE) {
        html.raw("<li data-run=\"")
            .attr(run.run.as_str())
            .raw("\"><span>")
            .text(&shown(zone, run.at, now))
            .raw("</span> <span>")
            .text(run.agent.name.as_str())
            .raw("</span><details><summary>Prompt</summary><pre>")
            .text(&run.prompt)
            .raw("</pre></details></li>");
    }
    html.raw("</ol>");
    if runs.len() > ACTIONS_PAGE {
        let oldest_shown = runs.get(ACTIONS_PAGE - 1).map(|(sequence, _)| *sequence);
        if let Some(sequence) = oldest_shown {
            html.raw("<p><a href=\"/task/")
                .attr(task.as_str())
                .raw("?before=")
                .text(&sequence.to_string())
                .raw("\">older runs</a></p>");
        }
    }
    html.raw("</section>");
}

/// The history of `task` that its page shows: the run records older than `before` (or the newest ones), and the newest
/// run of the task. The history is read on a blocking thread, as SQLite may wait for the daemon's writes; a history
/// file that is not there or has no record yet is the specified start of a home, with no run.
pub(crate) async fn task_history(
    home: &Home,
    task: &TaskId,
    before: Option<u64>,
) -> Result<TaskHistory, HistoryReadError> {
    let path = home.history_file();
    let task = task.clone();
    let read = tokio::task::spawn_blocking(move || {
        let empty = TaskHistory {
            page: Vec::new(),
            newest: None,
        };
        if !path.is_file() {
            return Ok(empty);
        }
        let reader = match Reader::open(&path) {
            Ok(reader) => reader,
            // A history no daemon has written to yet has no run of the task.
            Err(ReadError::Empty { .. }) => return Ok(empty),
            Err(source) => return Err(HistoryReadError::Read { source }),
        };
        let page = reader
            .task_run_records(&task, before, RECORDS_QUERY)
            .map_err(|source| HistoryReadError::Read { source })?;
        let newest = reader
            .task_run_records(&task, None, NonZeroUsize::MIN)
            .map_err(|source| HistoryReadError::Read { source })?
            .into_iter()
            .next();
        Ok(TaskHistory { page, newest })
    })
    .await;
    match read {
        Ok(result) => result,
        Err(source) => Err(HistoryReadError::Task { source }),
    }
}

/// The opening of a fenced block in a brief, which is also its close.
const FENCE: &str = "```";

/// The first part of a task's brief, which tells what the task is: its lines from the start up to, not including, the
/// first line that starts with `#` outside a fenced block.
pub(crate) fn intro(brief: &str) -> &str {
    let mut fenced = false;
    let mut offset = 0;
    for line in brief.split_inclusive('\n') {
        if line.starts_with(FENCE) {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            break;
        }
        offset += line.len();
    }
    brief.get(..offset).unwrap_or(brief)
}

/// Writes `text` with the parts between single backticks as `<code>`; a backtick that has no closing one is text.
fn inline_code(html: &mut Html, text: &str) {
    let mut rest = text;
    while let Some((before, after_open)) = rest.split_once('`') {
        match after_open.split_once('`') {
            Some((code, after_close)) => {
                html.text(before).raw("<code>").text(code).raw("</code>");
                rest = after_close;
            }
            None => break,
        }
    }
    html.text(rest);
}

/// Writes the paragraphs of `text`, which blank lines split; the lines of a paragraph are kept as they are.
fn paragraphs(html: &mut Html, text: &str) {
    let mut paragraph = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !paragraph.is_empty() {
                html.raw("<p>");
                inline_code(html, &paragraph);
                html.raw("</p>");
                paragraph.clear();
            }
        } else {
            if !paragraph.is_empty() {
                paragraph.push('\n');
            }
            paragraph.push_str(line);
        }
    }
}

/// Writes what the task is: its short description, the intro of its brief, and its whole task list folded.
fn about(html: &mut Html, found: &TaskRef<'_>) {
    let list = found.team.task_list();
    html.raw("<section id=\"about\"><p class=\"short-desc\"><strong>")
        .text(&list.list().display_short_desc())
        .raw("</strong></p>");
    paragraphs(html, intro(list.list().brief()));
    html.raw("<details><summary>Whole task list</summary><pre>")
        .text(list.text())
        .raw("</pre></details></section>");
}

#[cfg(test)]
mod intro_tests;

#[cfg(test)]
mod tests {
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

    /// The page of `task` of the fixture state, with `github_link`.
    fn page(state: &State, task: &TaskId, history: &TaskHistory, github_link: Option<&str>) -> String {
        let worktree = WorktreeFacts {
            github_link,
            size: &WorktreeSize::NotRun,
        };
        task_markup(state, task, Zone::Utc, None, history, None, worktree)
            .expect("task found in state")
            .to_string()
    }

    /// The fixture state with its teams, with the schema version updated to the current one.
    fn fixture_state() -> State {
        let json = include_str!("../tests/fixtures/state-teams.json");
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
}
