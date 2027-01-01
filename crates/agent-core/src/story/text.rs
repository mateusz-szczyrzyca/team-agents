//! The text of a story: what a person reads from the top of a round to its end.
//!
//! Nothing here reads a clock or a file: the records are the whole input. A text that a person may want to copy — a prompt
//! asked for whole, a pull request body, a review report, questions, a notification — is written as it was stored, between two
//! marker lines, never wrapped, indented or cut; a line of a story that summarizes a text (a step, the preview of a prompt)
//! is the only place text is shortened, and the line says so.

use std::collections::{BTreeMap, HashMap};

use crate::cli::{ActivityEvent, RunUsage};
use crate::decide::checks::{Change, FileChange, Lines};
use crate::decide::control::DecidedBy;
use crate::decide::opinion::MAX_OPINION_ATTEMPTS;
use crate::decide::round::AskReason;
use crate::history::{
    CheckOutcome, EventRecord, HistoryEvent, HowChosen, Launch, LostCause, LostKind, Record, RecordKind, RoundOpening,
    RoundSubject, RunChanges, RunEndRecord, RunSession, RunStart, RunWhy, SequencedRecord, Step, TeamStart,
};
use crate::ids::{AgentName, InvestigatorName, RoundId, RunId, TaskId, TeamId};
use crate::kinds::Role;
use crate::local_time::Zone;
use crate::log::render::event::{Detail, event_text};
use crate::protocol::{Client, ControlAction, Target};
use crate::state::{AnsweredVia, CommitId, PrNumber, RunEnd, Timestamp};

use super::{PREVIEW_LINES, PromptView, RunExit, RunFacts, Selection, StepView, StoryOptions, StoryStop, usage_line};

/// How many characters of an ID of a commit a story shows.
const SHORT_COMMIT_CHARS: usize = 7;

/// The page being written.
#[derive(Default)]
struct Page {
    /// The text so far.
    text: String,
    /// The byte budget and cancellation probe when bounded.
    limit: Option<(usize, Box<dyn Fn() -> bool + Send + Sync>)>,
    /// Why writing stopped, if it did.
    stopped: Option<StoryStop>,
    /// The zone the times of the page are written in; the RFC 3339 form of the files by default.
    zone: Zone,
    /// The usage of the runs that have a row; empty when the history keeps none, which tells no usage line.
    usage: BTreeMap<RunId, RunUsage>,
    /// How the process of each run that has a row ended; a run without one is told as before.
    exits: BTreeMap<RunId, RunExit>,
}

impl Page {
    /// Reserves `bytes` more of the budget and whether the render may continue.
    fn room(&mut self, bytes: usize) -> bool {
        if self.stopped.is_none() && self.limit.as_ref().is_some_and(|(_, cancelled)| cancelled()) {
            self.stopped = Some(StoryStop::Cancelled);
        }
        if self.stopped.is_none()
            && self
                .limit
                .as_ref()
                .is_some_and(|(limit, _)| self.text.len().saturating_add(bytes) > *limit)
        {
            self.stopped = Some(StoryStop::TooLarge);
        }
        self.stopped.is_none()
    }

    /// A line of `text`, indented by `indent` spaces.
    fn line(&mut self, indent: usize, text: &str) {
        if !self.room(indent.saturating_add(text.len()).saturating_add(1)) {
            return;
        }
        self.text.push_str(&" ".repeat(indent));
        self.text.push_str(text);
        self.text.push('\n');
    }

    /// An empty line.
    fn blank(&mut self) {
        if self.room(1) {
            self.text.push('\n');
        }
    }

    /// `text` as it was stored, between two marker lines that say what it is and how long.
    fn raw(&mut self, indent: usize, label: &str, text: &str) {
        self.line(indent, &format!("----- {label} ({} bytes) -----", text.len()));
        if !self.room(text.len()) {
            return;
        }
        self.text.push_str(text);
        if !text.ends_with('\n') {
            self.text.push('\n');
        }
        self.line(indent, &format!("----- end of {label} -----"));
    }

    /// A note that the history cut the fields in `cut` at its limit, when it cut any.
    fn cut_note(&mut self, indent: usize, stored: &SequencedRecord) {
        let fields: Vec<&str> = stored.cut.fields().collect();
        if !fields.is_empty() {
            self.line(indent, &format!("(cut at the history limit: {})", fields.join(", ")));
        }
    }
}

/// The story of `chosen`, which are the records of `selection` in the order of their time.
pub(super) fn render(
    chosen: &[&SequencedRecord],
    selection: &Selection,
    options: StoryOptions,
    zone: Zone,
    facts: &RunFacts,
    bounded: Option<(usize, Box<dyn Fn() -> bool + Send + Sync>)>,
) -> (String, Option<StoryStop>) {
    let mut page = Page {
        limit: bounded,
        zone,
        usage: facts.usage.clone(),
        exits: facts.exits.clone(),
        ..Page::default()
    };
    if !page.room(0) {
        return (page.text, page.stopped);
    }
    let team = chosen.first().map(|record| record.team.clone());
    let mut start = None;
    for record in chosen {
        if !page.room(0) {
            break;
        }
        if let Record::Team(team) = &record.record {
            start = Some((*record, team.as_ref()));
            break;
        }
    }
    match (selection, team) {
        (Selection::Round(round), Some(team)) => {
            round_part(&mut page, chosen, round, &team);
            team_part(&mut page, start, chosen, false);
            page.line(0, "Story");
            page.blank();
            let own = in_round(&mut page, chosen, round, true);
            blocks(&mut page, &own, options);
            no_pull_request(&mut page, &own);
        }
        (Selection::Team(team), _) => {
            page.line(0, &format!("Team {team}"));
            team_part(&mut page, start, chosen, true);
            for round in rounds_of(&mut page, chosen) {
                if !page.room(0) {
                    break;
                }
                page.blank();
                round_part(&mut page, chosen, &round, team);
                page.line(0, "Story");
                page.blank();
                let own = in_round(&mut page, chosen, &round, false);
                blocks(&mut page, &own, options);
                no_pull_request(&mut page, &own);
            }
            let mut alone: Vec<&SequencedRecord> = Vec::new();
            for record in chosen.iter().copied() {
                if !page.room(0) {
                    break;
                }
                if (record.rounds.is_empty() && !matches!(record.record, Record::Team(_))) || is_team_ended(record) {
                    alone.push(record);
                }
            }
            if !alone.is_empty() {
                page.blank();
                page.line(0, "Team events");
                page.blank();
                blocks(&mut page, &alone, options);
            }
        }
        (Selection::Round(_), None) => {}
    }
    (page.text, page.stopped)
}

/// Whether `record` is the end of the team.
const fn is_team_ended(record: &SequencedRecord) -> bool {
    matches!(
        &record.record,
        Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {})
    )
}

/// The records that belong to `round` and tell what happened in it, not its opening; `with_team_end` keeps the team end.
fn in_round<'a>(
    page: &mut Page,
    chosen: &[&'a SequencedRecord],
    round: &RoundId,
    with_team_end: bool,
) -> Vec<&'a SequencedRecord> {
    let mut own = Vec::new();
    for record in chosen.iter().copied() {
        if !page.room(0) {
            break;
        }
        if record.rounds.contains(round)
            && !matches!(record.record, Record::Round(_))
            && (with_team_end || !is_team_ended(record))
        {
            own.push(record);
        }
    }
    own
}

/// The rounds of the records, in the order they were opened in, and then the ones that have records but no opening.
fn rounds_of(page: &mut Page, chosen: &[&SequencedRecord]) -> Vec<RoundId> {
    let mut rounds: Vec<RoundId> = Vec::new();
    for record in chosen {
        if !page.room(0) {
            break;
        }
        if let Record::Round(opening) = &record.record
            && !rounds.contains(&opening.round)
        {
            rounds.push(opening.round.clone());
        }
    }
    for record in chosen {
        if !page.room(0) {
            break;
        }
        for round in &record.rounds {
            if !page.room(0) {
                break;
            }
            if !rounds.contains(round) {
                rounds.push(round.clone());
            }
        }
    }
    rounds
}

/// The heading of a round and its item in full.
fn round_part(page: &mut Page, chosen: &[&SequencedRecord], round: &RoundId, team: &TeamId) {
    page.line(0, &format!("Round {round} of team {team}"));
    let mut opening = None;
    for record in chosen {
        if !page.room(0) {
            return;
        }
        if let Record::Round(found) = &record.record
            && &found.round == round
        {
            opening = Some((*record, found.as_ref()));
            break;
        }
    }
    let Some((stored, opening)) = opening else {
        page.line(0, "(the opening of the round was not recorded)");
        page.blank();
        return;
    };
    subject(page, opening);
    page.cut_note(0, stored);
    page.blank();
}

/// What a round is about, in full.
fn subject(page: &mut Page, opening: &RoundOpening) {
    match &opening.subject {
        RoundSubject::Item(item) => {
            page.line(0, &format!("Item {}: {}", item.item, item.title));
            page.blank();
            page.line(0, &item.description);
            if let Some(expected) = &item.expected_result {
                page.blank();
                page.line(0, "Expected result:");
                page.line(0, expected);
            }
            if let Some(checks) = &item.checks {
                page.blank();
                page.line(0, "Checks:");
                page.line(0, checks);
            }
        }
        RoundSubject::Brief(brief) => {
            page.line(0, "Brief:");
            page.line(0, brief);
        }
    }
}

/// The start of the team and its agents; `with_list` adds the size of its task list.
fn team_part(
    page: &mut Page,
    start: Option<(&SequencedRecord, &TeamStart)>,
    chosen: &[&SequencedRecord],
    with_list: bool,
) {
    let Some((stored, start)) = start else {
        page.line(0, "(the start of the team was not recorded)");
        page.blank();
        return;
    };
    let (at, repo, base, merge) = (start.at, &start.repo, start.base_branch.as_str(), start.merge);
    page.line(
        0,
        &format!(
            "Team started {}: repo {repo}, base branch {base}, merge {merge}",
            page.zone.stamp(at)
        ),
    );
    if with_list {
        let (lines, bytes) = (start.task_list.lines().count(), start.task_list.len());
        page.line(0, &format!("Task list: {lines} lines, {bytes} bytes"));
    }
    page.cut_note(0, stored);
    page.blank();
    page.line(0, "Agents");
    for entry in &start.plan {
        if !page.room(0) {
            break;
        }
        let (pos, agent, role, chosen_how) = (entry.position, entry.agent.as_str(), entry.role, how(&entry.how));
        page.line(0, &format!("{pos}. {agent} — {role} — {chosen_how}"));
    }
    let mut next: u32 = start
        .plan
        .last()
        .map_or(1, |entry| entry.position.get().saturating_add(1));
    let mut seen: Vec<&str> = Vec::new();
    for record in chosen {
        if !page.room(0) {
            return;
        }
        if let Record::Event(event) = &record.record
            && let HistoryEvent::ReviewAsked { reviewer, among, .. } = &event.event
            && !seen.contains(&reviewer.as_str())
        {
            seen.push(reviewer.as_str());
            let names: Vec<&str> = among.iter().map(InvestigatorName::as_str).collect();
            let how = if names.is_empty() {
                "selected".to_owned()
            } else {
                format!("selected among {}", names.join(", "))
            };
            page.line(0, &format!("{next}. {} — reviewer — {how}", reviewer.as_str()));
            next = next.saturating_add(1);
        }
    }
    page.blank();
}

/// How an agent got its role, in words.
fn how(how: &HowChosen) -> String {
    match how {
        HowChosen::Named => "named on the command line".to_owned(),
        HowChosen::NamedByFlag => "named by --coordinator".to_owned(),
        HowChosen::NamedByLine => "named by the Coordinator: line of the task list".to_owned(),
        HowChosen::Drawn { among } => {
            let names: Vec<&str> = among.iter().map(AgentName::as_str).collect();
            format!("drawn at random among {}", names.join(", "))
        }
        HowChosen::ConfiguredOrder => "a worker, in the order of the configuration".to_owned(),
    }
}

/// Says that a round has no pull request in the history, when it has none.
fn no_pull_request(page: &mut Page, records: &[&SequencedRecord]) {
    let mut has = false;
    for record in records {
        if !page.room(0) {
            return;
        }
        if matches!(&record.record, Record::Event(event) if is_pull_request(&event.event)) {
            has = true;
            break;
        }
    }
    if !has {
        page.blank();
        page.line(0, "no pull request recorded for this round");
    }
}

/// Whether an event is about a pull request.
const fn is_pull_request(event: &HistoryEvent) -> bool {
    matches!(
        event,
        HistoryEvent::PullOpened { .. }
            | HistoryEvent::PullPushed { .. }
            | HistoryEvent::PullReady { .. }
            | HistoryEvent::ReviewAsked { .. }
            | HistoryEvent::ReviewSubmitted { .. }
            | HistoryEvent::FindingExplained { .. }
            | HistoryEvent::FindingAccepted { .. }
            | HistoryEvent::FindingRejected { .. }
            | HistoryEvent::FindingRaised { .. }
            | HistoryEvent::SecondOpinionAsked { .. }
            | HistoryEvent::SecondOpinionEnded { .. }
            | HistoryEvent::FindingConfirmed { .. }
            | HistoryEvent::FindingNotConfirmed { .. }
            | HistoryEvent::FixPassStarted { .. }
            | HistoryEvent::PullApproved { .. }
            | HistoryEvent::PullMerged { .. }
            | HistoryEvent::PullHandedOver { .. }
            | HistoryEvent::PullClosed { .. }
    )
}

/// Everything recorded about one run.
#[derive(Debug, Default)]
struct RunBlock<'a> {
    /// The run, when no start is recorded.
    run: Option<&'a RunId>,
    /// How it started.
    start: Option<(&'a SequencedRecord, &'a RunStart)>,
    /// How its process started.
    launch: Option<(&'a SequencedRecord, &'a Launch)>,
    /// Its steps.
    steps: Vec<(&'a SequencedRecord, &'a Step)>,
    /// Its sessions.
    sessions: Vec<&'a RunSession>,
    /// How it ended.
    end: Option<(&'a SequencedRecord, &'a RunEndRecord)>,
    /// Why the harness stopped this run; absent for human stops and older histories.
    stop_cause: Option<crate::state::StopCause>,
    /// What it changed.
    changes: Option<&'a RunChanges>,
    /// Why its starting commit could not be captured.
    head_lost: Option<(&'a SequencedRecord, LostCause, &'a str)>,
    /// Why its changes could not be captured or written.
    changes_lost: Option<(&'a SequencedRecord, LostCause, &'a str)>,
}

/// One thing the story tells, at its place in time.
#[derive(Debug)]
enum Item<'a> {
    /// A run, with all that was recorded about it, at its first record.
    Run(usize),
    /// An event.
    Event(&'a SequencedRecord, &'a EventRecord),
}

/// Tells `records`, in the order they come, as runs and events.
fn blocks(page: &mut Page, records: &[&SequencedRecord], options: StoryOptions) {
    let mut items: Vec<Item<'_>> = Vec::new();
    let mut runs: Vec<RunBlock<'_>> = Vec::new();
    let mut index: HashMap<&RunId, usize> = HashMap::new();
    for stored in records {
        if !page.room(0) {
            break;
        }
        let run_of = match &stored.record {
            Record::Run(start) => Some(&start.run),
            Record::Launch(launch) => Some(&launch.run),
            Record::Step(step) => Some(&step.run),
            Record::RunStopCause { run, .. } => Some(run),
            Record::RunEnd(end) => Some(&end.run),
            Record::Changes(changes) => Some(&changes.run),
            Record::Session(session) => Some(&session.run),
            Record::Team(_) | Record::Round(_) | Record::Event(_) | Record::Snapshot(_) => None,
        };
        if let Some(run) = run_of {
            let at = *index.entry(run).or_insert_with(|| {
                runs.push(RunBlock {
                    run: Some(run),
                    ..RunBlock::default()
                });
                items.push(Item::Run(runs.len() - 1));
                runs.len() - 1
            });
            if let Some(entry) = runs.get_mut(at) {
                match &stored.record {
                    Record::Run(start) => entry.start = Some((stored, start)),
                    Record::Launch(launch) => entry.launch = Some((stored, launch)),
                    Record::Step(step) => entry.steps.push((stored, step)),
                    Record::RunStopCause { cause, .. } => entry.stop_cause = Some(*cause),
                    Record::RunEnd(end) => entry.end = Some((stored, end)),
                    Record::Changes(changes) => entry.changes = Some(changes),
                    Record::Session(session) => entry.sessions.push(session),
                    Record::Team(_) | Record::Round(_) | Record::Event(_) | Record::Snapshot(_) => {}
                }
            }
        } else if let Record::Event(event) = &stored.record
            && !attach_run_loss(&mut runs, stored, &event.event)
        {
            items.push(Item::Event(stored, event));
        }
    }
    if !page.room(0) {
        return;
    }
    order_review_runs(page, &mut items, &runs, records);
    for item in items {
        if !page.room(0) {
            break;
        }
        match item {
            Item::Run(at) => {
                if let Some(entry) = runs.get(at) {
                    run_block(page, entry, options);
                }
            }
            Item::Event(stored, event) => event_block(page, stored, event),
        }
    }
}

/// The review pass whose adjacent runs may share a presentation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReviewGroup<'a> {
    /// Team owning the review, since pull request numbers are repository-local.
    team: &'a TeamId,
    /// Pull request being reviewed.
    pr: PrNumber,
    /// Zero-based pass, as stored in both requests and run starts.
    pass: u32,
}

/// A reviewer run's group and task; other entries are ordering boundaries.
fn review_run<'a>(item: &Item<'a>, runs: &[RunBlock<'a>]) -> Option<(ReviewGroup<'a>, &'a TaskId)> {
    let Item::Run(index) = item else { return None };
    let (_, start) = runs.get(*index)?.start?;
    if start.role != Role::Reviewer {
        return None;
    }
    let RunWhy::Review { pr, pass } = start.why else {
        return None;
    };
    Some((
        ReviewGroup {
            team: &start.team,
            pr,
            pass,
        },
        &start.task,
    ))
}

/// The review pass an item belongs to: a reviewer's run for it, or the report that reviewer submitted for it.
fn review_pass<'a>(item: &Item<'a>, runs: &[RunBlock<'a>]) -> Option<ReviewGroup<'a>> {
    let Item::Event(_, event) = item else {
        return review_run(item, runs).map(|(group, _)| group);
    };
    let HistoryEvent::ReviewSubmitted { pr, pass, .. } = &event.event else {
        return None;
    };
    Some(ReviewGroup {
        team: &event.team,
        pr: *pr,
        pass: *pass,
    })
}

/// Orders only complete, uninterrupted review groups by their first recorded requests.
/// Missing requests keep the entire group's chronology; a stable sort keeps repeated runs in order.
fn order_review_runs<'a>(
    page: &mut Page,
    items: &mut [Item<'a>],
    runs: &[RunBlock<'a>],
    records: &[&'a SequencedRecord],
) {
    let mut requested = HashMap::new();
    for (order, stored) in records.iter().enumerate() {
        if !page.room(0) {
            return;
        }
        if let Record::Event(event) = &stored.record
            && let HistoryEvent::ReviewAsked { pr, pass, task, .. } = &event.event
        {
            let group = ReviewGroup {
                team: &event.team,
                pr: *pr,
                pass: *pass,
            };
            requested.entry((group, task)).or_insert(order);
        }
    }
    // A reviewer that ran and reported before the other one's run was recorded would put its report between the two
    // runs; the runs of the pass are told first, in the order of their requests, and the reports after them.
    for stretch in items
        .chunk_by_mut(|left, right| review_pass(left, runs).is_some_and(|pass| review_pass(right, runs) == Some(pass)))
    {
        if !page.room(0) {
            return;
        }
        let asked = |item: &Item<'a>| review_run(item, runs).and_then(|key| requested.get(&key).copied());
        let all_asked = stretch
            .iter()
            .all(|item| matches!(item, Item::Event(..)) || asked(item).is_some());
        if all_asked {
            stretch.sort_by_key(|item| matches!(item, Item::Event(..)));
        }
    }
    for group in items.chunk_by_mut(|left, right| match (review_run(left, runs), review_run(right, runs)) {
        (Some((left, _)), Some((right, _))) => left == right,
        _ => false,
    }) {
        if !page.room(0) {
            return;
        }
        let order = |item: &Item<'a>| review_run(item, runs).and_then(|key| requested.get(&key).copied());
        if group.iter().all(|item| order(item).is_some()) {
            group.sort_by_key(order);
        }
    }
}

/// The time and the text that open an entry of the story.
fn entry(page: &mut Page, at: Timestamp, text: &str) {
    let when = page.zone.stamp(at);
    page.line(0, &format!("{when}  {text}"));
}

/// A run: who, why, where, how long, its prompt, its command, its steps, its end and its changes.
fn run_block(page: &mut Page, block: &RunBlock<'_>, options: StoryOptions) {
    let Some((stored, start)) = block.start else {
        let run = block.run.map_or_else(String::new, ToString::to_string);
        let at = block.launch.map(|(s, _)| s.at).or_else(|| block.end.map(|(s, _)| s.at));
        let missing = format!("run {run}: the start of the run was not recorded");
        match at {
            Some(at) => entry(page, at, &missing),
            None => page.line(0, &missing),
        }
        run_rest(page, block, None, options);
        return;
    };
    let model = start
        .agent
        .model
        .as_ref()
        .map_or_else(String::new, |m| format!(", {m}"));
    let (id, a, role, reason) = (&start.run, &start.agent, start.role, why(&start.why));
    let (name, tier, cli) = (&a.name, a.tier, a.cli);
    entry(
        page,
        start.at,
        &format!("run {id}: {name} ({tier}, {cli}{model}) as {role}, because {reason}"),
    );
    let (task, wt, branch) = (&start.task, start.worktree.as_path().display(), start.branch.as_str());
    page.line(4, &format!("task {task}; worktree {wt}, branch {branch}"));
    page.cut_note(4, stored);
    run_rest(page, block, Some(start), options);
}

/// Why a run started, in words.
fn why(why: &RunWhy) -> String {
    match why {
        RunWhy::FirstRun => "it is the first run of the task".to_owned(),
        RunWhy::Item { item } => format!("the task was given item {item}"),
        RunWhy::WakeUp => "a message or a board item woke the task".to_owned(),
        RunWhy::Request { asked_by: Some(run) } => format!("a worker serves a request of run {run}"),
        RunWhy::Request { asked_by: None } => "a worker serves a request".to_owned(),
        RunWhy::FixPass { number } => format!("fix pass {number} of the item"),
        RunWhy::SecondOpinion { pr, pass } => format!("a second opinion on pull request #{pr}, fix pass {pass}"),
        RunWhy::Review { pr, pass } => format!("a review of pull request #{pr}, pass {}", pass.saturating_add(1)),
        RunWhy::AskHuman => "the fix passes are used up: the human is asked".to_owned(),
        RunWhy::VerdictMissing => "the report had no verdict: it is asked again".to_owned(),
        RunWhy::Checks => "the checks before a review sent the round back".to_owned(),
        RunWhy::Answers => "the human answered the questions of the task".to_owned(),
        RunWhy::ResumedByHuman => "the human stopped the task and let it go on".to_owned(),
        RunWhy::Continuation => "the task goes on after a restart, a hang or a limit".to_owned(),
        RunWhy::TurnLimit => "the previous run reached its turn limit".to_owned(),
    }
}

/// The rest of a run: how long, the prompt, the command, the steps, the end and the changes.
fn run_rest(page: &mut Page, block: &RunBlock<'_>, start: Option<&RunStart>, options: StoryOptions) {
    match (start, block.end) {
        (Some(start), Some((_, end))) => page.line(4, &took(start.at, end.at)),
        (None, Some(_)) => {}
        (_, None) => {
            let msg = "no end recorded (the run is going, or the daemon did not see it end)";
            page.line(4, msg);
        }
    }
    if let Some(start) = start {
        prompt(page, start, block, options);
    }
    if let Some((stored, launch)) = block.launch {
        command(page, stored, launch, start, block);
    } else if let Some((lost, cause, detail)) = block.head_lost {
        page.line(4, &format!("commit before launch: unknown ({cause}: {detail})"));
        page.cut_note(4, lost);
    }
    steps(page, block, options);
    for s in &block.sessions {
        page.line(
            4,
            &format!("session {} observed at {}", s.session.as_str(), page.zone.stamp(s.at)),
        );
    }
    if let Some((stored, end)) = block.end {
        page.line(
            4,
            &format!(
                "ended: {}",
                ended_with_cause(&end.end, page.exits.get(&end.run).copied(), page.zone, block.stop_cause)
            ),
        );
        if let Some(message) = &end.final_message {
            page.raw(4, "final message", message);
        }
        page.cut_note(4, stored);
        if !page.usage.is_empty() {
            let line = usage_line(&end.run, page.usage.get(&end.run));
            page.line(4, &line);
        }
    }
    match (block.changes, block.changes_lost, block.end) {
        (Some(changes), _, _) => changed(page, changes),
        (None, Some((lost, cause, detail)), _) => {
            page.line(4, &format!("changes: not recorded ({cause}: {detail})"));
            page.cut_note(4, lost);
        }
        // A run that ended has a record of what it changed: the snapshot of it is what is missing.
        (None, None, Some(_)) => page.line(4, "changes: not recorded"),
        (None, None, None) => {}
    }
}

/// Attaches a task-scoped head or change loss note to its [`RunBlock`] when that run is present.
fn attach_run_loss<'a>(runs: &mut [RunBlock<'a>], stored: &'a SequencedRecord, event: &'a HistoryEvent) -> bool {
    let HistoryEvent::Lost {
        task: Some(task),
        what,
        cause,
        detail,
    } = event
    else {
        return false;
    };
    let matches_task = |r: &&mut RunBlock<'a>| r.start.is_some_and(|(_, s)| &s.task == task);
    if *cause == LostCause::CaptureHead
        && let Some(run) = runs
            .iter_mut()
            .rev()
            .filter(matches_task)
            .find(|r| r.head_lost.is_none())
    {
        run.head_lost = Some((stored, *cause, detail));
        return true;
    }
    if *what == LostKind::Record(RecordKind::Changes)
        && let Some(run) = runs
            .iter_mut()
            .rev()
            .filter(matches_task)
            .find(|r| r.changes.is_none() && r.changes_lost.is_none())
    {
        run.changes_lost = Some((stored, *cause, detail));
        return true;
    }
    false
}

/// How long a run took, in words; a clock that went back is said, not hidden.
fn took(from: Timestamp, to: Timestamp) -> String {
    let span = to.as_utc() - from.as_utc();
    if span.is_negative() {
        return "took no time that can be told: the clock went back".to_owned();
    }
    let seconds = span.whole_seconds();
    if seconds == 0 && span.subsec_nanoseconds() > 0 {
        return "took under 1s".to_owned();
    }
    let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("took {rest}s"),
        (0, _) => format!("took {minutes}m {rest:02}s"),
        _ => format!("took {hours}h {minutes:02}m {rest:02}s"),
    }
}

/// The prompt of a run: its size and its first lines, or all of it.
fn prompt(page: &mut Page, start: &RunStart, block: &RunBlock<'_>, options: StoryOptions) {
    let lines = start.prompt.lines().count();
    page.line(4, &format!("prompt: {lines} lines, {} bytes", start.prompt.len()));
    if let Some((stored, _)) = block.start {
        page.cut_note(4, stored);
    }
    match options.prompts {
        PromptView::Whole => page.raw(4, "prompt", &start.prompt),
        PromptView::Preview => {
            for line in start.prompt.lines().take(PREVIEW_LINES) {
                page.line(6, line);
            }
            if lines > PREVIEW_LINES {
                page.line(6, &format!("… {} more lines", lines - PREVIEW_LINES));
            }
        }
    }
}

/// The command line a process was started with; an argument that is the prompt is shown as `<the prompt>`.
fn command(page: &mut Page, stored: &SequencedRecord, launch: &Launch, start: Option<&RunStart>, block: &RunBlock<'_>) {
    let args = launch.args.iter().map(|arg| match start {
        Some(start) if !arg.is_empty() && *arg == start.prompt => "<the prompt>".to_owned(),
        _ => quoted(arg),
    });
    let words: Vec<String> = std::iter::once(quoted(&launch.program)).chain(args).collect();
    page.line(4, &format!("command: {}", words.join(" ")));
    page.cut_note(4, stored);
    let head = launch.head.as_ref().map_or_else(
        || match block.head_lost {
            Some((_, cause, detail)) => format!("unknown ({cause}: {detail})"),
            None => "unknown (git could not say)".to_owned(),
        },
        short,
    );
    let in_file = if launch.prompt_in_file {
        ", the prompt in a file"
    } else {
        ""
    };
    let (at, dir) = (launch.at, launch.working_dir.as_path().display());
    page.line(
        4,
        &format!("started {} in {dir}, at commit {head}{in_file}", page.zone.stamp(at)),
    );
    if let Some((lost, _, _)) = block.head_lost {
        page.cut_note(4, lost);
    }
}

/// `text` as a shell would need it written, when that differs.
fn quoted(text: &str) -> String {
    let plain = !text.is_empty()
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '=' | '@' | '%' | '+' | ',' | '-')
        });
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The first characters of a commit's ID.
fn short(commit: &CommitId) -> String {
    commit.as_str().chars().take(SHORT_COMMIT_CHARS).collect()
}

/// The steps of a run, numbered, or how many they were.
fn steps(page: &mut Page, block: &RunBlock<'_>, options: StoryOptions) {
    match options.steps {
        StepView::LeftOut => page.line(4, &format!("steps: {} (left out)", block.steps.len())),
        StepView::Listed | StepView::Whole => {
            if block.steps.is_empty() {
                page.line(4, "steps: none");
                return;
            }
            page.line(4, &format!("steps ({}):", block.steps.len()));
            let detail = if options.steps == StepView::Whole {
                Detail::Full
            } else {
                Detail::Brief
            };
            let mut listed: Vec<&(&SequencedRecord, &Step)> = block.steps.iter().collect();
            listed.sort_by_key(|(_, step)| step.number);
            for (stored, s) in listed {
                if !page.room(0) {
                    break;
                }
                let cut: Vec<&str> = stored.cut.fields().collect();
                let note = if cut.is_empty() {
                    String::new()
                } else {
                    format!(" (cut: {})", cut.join(", "))
                };
                let (n, at, text) = (s.number, s.at, step_text(&s.event, detail));
                page.line(6, &format!("{n}. {} {text}{note}", page.zone.stamp(at)));
            }
        }
    }
}

/// A step as `kind: what`, on one line as the log shows it; a message is `message:` and its text, whole when `detail` says so.
fn step_text(event: &ActivityEvent, detail: Detail) -> String {
    let text = event_text(event, detail);
    match event {
        ActivityEvent::Text(_) => format!("message: {text}"),
        ActivityEvent::Command(_)
        | ActivityEvent::FileEdit { .. }
        | ActivityEvent::BusCall { .. }
        | ActivityEvent::ToolCall { .. }
        | ActivityEvent::Ended { .. }
        | ActivityEvent::Error(_)
        | ActivityEvent::Info(_)
        | ActivityEvent::Control { .. } => text,
    }
}

/// Who used a control, in words.
fn client(client: &Client) -> String {
    match client {
        Client::Cli => "from the terminal".to_owned(),
        Client::Dashboard { login } => format!("through the dashboard as {}", login.as_str()),
        Client::Run { task } => format!("from a run of {task}"),
    }
}

/// A stopped run's persisted harness cause, with its process exit when known.
fn ended_with_cause(end: &RunEnd, exit: Option<RunExit>, zone: Zone, cause: Option<crate::state::StopCause>) -> String {
    let cause = cause.filter(|cause| *cause != crate::state::StopCause::Human);
    if let (RunEnd::Stopped, Some(cause)) = (end, cause) {
        return with_exit(format!("stopped by the harness: {cause}"), end, exit);
    }
    ended(end, exit, zone)
}

/// How a run ended, in words, with the exit of its process when that adds something: the end that already tells its
/// exit code (no `STATUS:` line) tells no second one.
fn ended(end: &RunEnd, exit: Option<RunExit>, zone: Zone) -> String {
    with_exit(run_end(end, zone), end, exit)
}

/// Append process exit details unless the end description already includes them.
fn with_exit(told: String, end: &RunEnd, exit: Option<RunExit>) -> String {
    match (end, exit) {
        (RunEnd::NoStatus { .. }, _) | (_, None) => told,
        (_, Some(RunExit::Code(code))) => format!("{told} (exit code {code})"),
        (_, Some(RunExit::Signal(signal))) => format!("{told} (signal {signal})"),
    }
}

/// How a run ended, in words.
fn run_end(end: &RunEnd, zone: Zone) -> String {
    match end {
        RunEnd::Reported { outcome } => format!("reported {outcome}"),
        RunEnd::NoStatus { exit_code: Some(code) } => format!("no STATUS line (exit code {code})"),
        RunEnd::NoStatus { exit_code: None } => "no STATUS line (ended by a signal)".to_owned(),
        RunEnd::QuotaExhausted { resets_at: Some(at) } => format!("quota exhausted (back at {})", zone.stamp(*at)),
        RunEnd::QuotaExhausted { resets_at: None } => "quota exhausted".to_owned(),
        RunEnd::TurnLimit => "turn limit reached".to_owned(),
        RunEnd::RateLimited => "rate limited".to_owned(),
        RunEnd::Hung => "hung: stopped by the watchdog".to_owned(),
        RunEnd::Stopped => "stopped by the human".to_owned(),
    }
}

/// What a run changed: the heads, the commits, the files and what was left uncommitted.
fn changed(page: &mut Page, changes: &RunChanges) {
    let head = |head: &Option<CommitId>| head.as_ref().map_or_else(|| "unknown".to_owned(), short);
    let (before, after) = (head(&changes.head_before), head(&changes.head_after));
    page.line(4, &format!("changes: head {before} → {after}"));
    for commit in &changes.commits {
        page.line(6, &format!("commit {} {}", short(&commit.id), commit.subject));
    }
    for file in &changes.files {
        page.line(6, &file_text(file));
    }
    for file in &changes.uncommitted {
        page.line(6, &format!("uncommitted: {}", file_text(file)));
    }
}

/// A changed file as `how path (+added -removed)`.
fn file_text(file: &FileChange) -> String {
    let lines = match file.lines {
        Lines::Text { added, removed } => format!("(+{added} -{removed})"),
        Lines::Binary => "(binary)".to_owned(),
    };
    let path = file.path.as_str();
    match &file.change {
        Change::Added => format!("added {path} {lines}"),
        Change::Modified => format!("modified {path} {lines}"),
        Change::Deleted => format!("deleted {path} {lines}"),
        Change::Renamed { from } => format!("renamed {} → {path} {lines}", from.as_str()),
    }
}

/// An event: one line with its time, and the texts it carries whole.
fn event_block(page: &mut Page, stored: &SequencedRecord, record: &EventRecord) {
    let at = record.at;
    match &record.event {
        HistoryEvent::Gate {
            task,
            started_at,
            record: g,
        } => {
            let (log, how, sum) = (
                g.result.log.as_path().display(),
                took(*started_at, g.result.finished_at),
                g.summary(),
            );
            entry(page, at, &format!("gate for task {task}: {sum} ({how}); output {log}"));
        }
        HistoryEvent::Checked {
            head, issues, outcome, ..
        } => checked(page, at, head, issues, outcome),
        HistoryEvent::Controlled {
            action,
            target,
            by,
            tasks,
            decided_by,
        } => controlled(page, at, *action, target, by, tasks, decided_by.as_ref()),
        HistoryEvent::SerenaReminded { run, searches, cli, .. } => {
            let name = cli.as_str();
            entry(
                page,
                at,
                &format!("run {run} was told to find code with Serena after {searches} searches without it ({name})"),
            );
        }
        HistoryEvent::SplitDecision {
            task,
            item,
            decision,
            corrections,
            reason,
            ..
        } => {
            entry(
                page,
                at,
                &format!("task {task}: split of item {item} {decision} after {corrections} corrections"),
            );
            page.raw(2, "decision reason", reason);
        }
        HistoryEvent::QuestionAsked { task, number, text } => {
            entry(page, at, &format!("task {task} asked the human (questions {number})"));
            page.raw(2, "questions", text);
        }
        HistoryEvent::QuestionAnswered {
            task,
            number,
            text,
            via,
            by,
        } => answered(page, at, task, *number, text, *via, by.as_ref()),
        HistoryEvent::Notified { task, title, body } => {
            let about = match task {
                Some(task) if !title.contains(task.as_str()) => format!(" (task {task})"),
                _ => String::new(),
            };
            entry(page, at, &format!("notification sent: {title}{about}"));
            page.raw(2, "notification", body);
        }
        HistoryEvent::RoundClosed { round, end } => entry(page, at, &format!("round {round} closed: {end}")),
        HistoryEvent::TeamEnded {} => entry(page, at, "team ended"),
        HistoryEvent::Lost {
            what, cause, detail, ..
        } => {
            entry(page, at, &format!("a {what} record is missing ({cause}): {detail}"));
        }
        event @ (HistoryEvent::Checkpoint { .. }
        | HistoryEvent::PullOpened { .. }
        | HistoryEvent::PullPushed { .. }
        | HistoryEvent::PullReady { .. }
        | HistoryEvent::ReviewAsked { .. }
        | HistoryEvent::ReviewSubmitted { .. }
        | HistoryEvent::FindingExplained { .. }
        | HistoryEvent::FindingAccepted { .. }
        | HistoryEvent::FindingRejected { .. }
        | HistoryEvent::FindingRaised { .. }
        | HistoryEvent::SecondOpinionAsked { .. }
        | HistoryEvent::SecondOpinionEnded { .. }
        | HistoryEvent::FindingConfirmed { .. }
        | HistoryEvent::FindingNotConfirmed { .. }
        | HistoryEvent::FixPassStarted { .. }
        | HistoryEvent::PullApproved { .. }
        | HistoryEvent::PullMerged { .. }
        | HistoryEvent::PullHandedOver { .. }
        | HistoryEvent::PullClosed { .. }) => pull_request_event(page, at, event),
    }
    page.cut_note(2, stored);
}

/// The checks before a review found issues.
fn checked(page: &mut Page, at: Timestamp, head: &CommitId, issues: &[String], outcome: &CheckOutcome) {
    let plural = if issues.len() == 1 { "issue" } else { "issues" };
    let (n, h) = (issues.len(), short(head));
    entry(page, at, &format!("checks before a review found {n} {plural} at {h}:"));
    for issue in issues {
        page.line(2, &format!("- {issue}"));
    }
    page.line(2, &outcome_text(outcome));
}

/// The human, a supervisor or a run answered a task's questions.
fn answered(
    page: &mut Page,
    at: Timestamp,
    task: &TaskId,
    number: std::num::NonZeroU32,
    text: &str,
    via: AnsweredVia,
    by: Option<&DecidedBy>,
) {
    let via = channel(via);
    let said = match by {
        None => format!("task {task}: the human answered questions {number} ({via})"),
        Some(decider) => format!("task {task}: questions {number} answered by {decider} ({via})"),
    };
    entry(page, at, &said);
    page.raw(2, "answered questions", text);
}

/// The human, a supervisor or a run used a control.
fn controlled(
    page: &mut Page,
    at: Timestamp,
    action: ControlAction,
    target: &Target,
    by: &Client,
    tasks: &[TaskId],
    decided_by: Option<&DecidedBy>,
) {
    let list: Vec<String> = tasks.iter().map(|task| format!("task {task}")).collect();
    let reached = if list.is_empty() {
        "no task".to_owned()
    } else {
        list.join(", ")
    };
    let (v, t, w) = (control_verb(action), target_text(target), client(by));
    let who = decided_by.map_or_else(|| "the human".to_owned(), ToString::to_string);
    entry(page, at, &format!("{who} {v} {t} ({w}); reached {reached}"));
}

/// Renders finding evidence separately from the pull request lifecycle.
fn pull_request_event(page: &mut Page, at: Timestamp, event: &HistoryEvent) {
    match event {
        HistoryEvent::FindingExplained {
            pr,
            number,
            pass,
            by,
            why,
        }
        | HistoryEvent::FindingAccepted {
            pr,
            number,
            pass,
            by,
            why,
        }
        | HistoryEvent::FindingRejected {
            pr,
            number,
            pass,
            by,
            why,
        }
        | HistoryEvent::FindingRaised {
            pr,
            number,
            pass,
            by,
            why,
        } => {
            finding_evidence(page, at, event.kind(), (*pr, *number, *pass, by), why);
        }
        HistoryEvent::SecondOpinionEnded {
            pr,
            number,
            pass,
            by,
            why,
            attempt,
        } => {
            let action = if attempt.get() < u32::from(MAX_OPINION_ATTEMPTS) {
                "second opinion replaced"
            } else {
                "second opinion exhausted"
            };
            opinion_evidence(page, at, (action, event.kind()), (*pr, *number, *pass, by), why);
        }
        HistoryEvent::SecondOpinionAsked {
            pr,
            number,
            pass,
            by,
            why,
        }
        | HistoryEvent::FindingConfirmed {
            pr,
            number,
            pass,
            by,
            why,
        }
        | HistoryEvent::FindingNotConfirmed {
            pr,
            number,
            pass,
            by,
            why,
        } => {
            let action = if matches!(event, HistoryEvent::SecondOpinionAsked { .. }) {
                "second opinion requested"
            } else if matches!(event, HistoryEvent::FindingConfirmed { .. }) {
                "finding confirmed"
            } else {
                "finding not confirmed"
            };
            opinion_evidence(page, at, (action, event.kind()), (*pr, *number, *pass, by), why);
        }
        HistoryEvent::PullOpened { .. }
        | HistoryEvent::PullPushed { .. }
        | HistoryEvent::PullReady { .. }
        | HistoryEvent::ReviewAsked { .. }
        | HistoryEvent::ReviewSubmitted { .. }
        | HistoryEvent::FixPassStarted { .. }
        | HistoryEvent::PullApproved { .. }
        | HistoryEvent::PullMerged { .. }
        | HistoryEvent::PullHandedOver { .. }
        | HistoryEvent::PullClosed { .. }
        | HistoryEvent::SplitDecision { .. }
        | HistoryEvent::Gate { .. }
        | HistoryEvent::Checked { .. }
        | HistoryEvent::QuestionAsked { .. }
        | HistoryEvent::QuestionAnswered { .. }
        | HistoryEvent::Controlled { .. }
        | HistoryEvent::SerenaReminded { .. }
        | HistoryEvent::Notified { .. }
        | HistoryEvent::RoundClosed { .. }
        | HistoryEvent::Checkpoint { .. }
        | HistoryEvent::Lost { .. }
        | HistoryEvent::TeamEnded {} => pull_lifecycle_event(page, at, event),
    }
}

/// An event of a pull request, from its opening to its end; any other event is not told here.
fn pull_lifecycle_event(page: &mut Page, at: Timestamp, event: &HistoryEvent) {
    match event {
        HistoryEvent::PullOpened {
            number,
            branch,
            head,
            title,
            body,
        } => {
            opened_pull(page, at, *number, (branch, head), (title, body));
        }
        HistoryEvent::PullPushed { pr, head } => {
            entry(page, at, &format!("pull request #{pr}: pushed {}", short(head)));
        }
        HistoryEvent::PullReady { pr } => entry(page, at, &format!("pull request #{pr} marked ready for review")),
        HistoryEvent::ReviewAsked {
            pr,
            pass,
            head,
            reviewer,
            task,
            ..
        } => {
            let (p, r, h) = (pass.saturating_add(1), reviewer.as_str(), short(head));
            entry(
                page,
                at,
                &format!("review pass {p} of #{pr} asked of {r} (task {task}) at {h}"),
            );
        }
        HistoryEvent::ReviewSubmitted {
            pr,
            pass,
            reviewer,
            verdict,
            report,
            ..
        } => {
            let (p, r) = (pass.saturating_add(1), reviewer.as_str());
            entry(page, at, &format!("review pass {p} of #{pr} by {r}: {verdict}"));
            page.raw(2, "review report", report);
        }
        HistoryEvent::FixPassStarted { pr, pass, of, findings } => {
            entry(page, at, &format!("fix pass {pass} of {of} on #{pr} started"));
            page.raw(2, "findings sent to the team", findings);
        }
        HistoryEvent::PullApproved { pr } => entry(page, at, &format!("pull request #{pr} approved by all reviews")),
        HistoryEvent::PullMerged { pr, commit: Some(c) } => {
            entry(page, at, &format!("pull request #{pr} merged as {}", short(c)));
        }
        HistoryEvent::PullMerged { pr, commit: None } => {
            let msg = format!("pull request #{pr} merged (the merge commit was not recorded)");
            entry(page, at, &msg);
        }
        HistoryEvent::PullHandedOver { pr } => {
            let msg = format!("pull request #{pr} approved and handed to the human (--no-merge)");
            entry(page, at, &msg);
        }
        HistoryEvent::PullClosed { pr } => entry(page, at, &format!("pull request #{pr} closed without a merge")),
        HistoryEvent::FindingExplained { .. }
        | HistoryEvent::FindingAccepted { .. }
        | HistoryEvent::FindingRejected { .. }
        | HistoryEvent::FindingRaised { .. }
        | HistoryEvent::SecondOpinionAsked { .. }
        | HistoryEvent::SecondOpinionEnded { .. }
        | HistoryEvent::FindingConfirmed { .. }
        | HistoryEvent::FindingNotConfirmed { .. }
        | HistoryEvent::SplitDecision { .. }
        | HistoryEvent::Gate { .. }
        | HistoryEvent::Checked { .. }
        | HistoryEvent::QuestionAsked { .. }
        | HistoryEvent::QuestionAnswered { .. }
        | HistoryEvent::Controlled { .. }
        | HistoryEvent::SerenaReminded { .. }
        | HistoryEvent::Notified { .. }
        | HistoryEvent::RoundClosed { .. }
        | HistoryEvent::Lost { .. }
        // A checkpoint is a recovery point that the history's queries read; the story does not tell it, or it
        // would repeat after every step of the round the step it follows.
        | HistoryEvent::Checkpoint { .. }
        | HistoryEvent::TeamEnded {} => {}
    }
}

/// The opening of a pull request and its original description.
fn opened_pull(
    page: &mut Page,
    at: Timestamp,
    number: crate::state::PrNumber,
    (branch, head): (&crate::ids::BranchName, &CommitId),
    (title, body): (&str, &str),
) {
    let (b, h) = (branch.as_str(), short(head));
    entry(page, at, &format!("pull request #{number} opened: branch {b} at {h}"));
    page.line(2, &format!("title: {title}"));
    page.raw(2, "pull request body", body);
}

/// An opinion step with its cause or evidence visible before the retained full text.
fn opinion_evidence(
    page: &mut Page,
    at: Timestamp,
    (action, kind): (&str, crate::history::EventKind),
    (pr, number, pass, by): (crate::state::PrNumber, std::num::NonZeroU32, u32, &AgentName),
    why: &str,
) {
    let first = why.lines().next().map_or("", str::trim);
    entry(
        page,
        at,
        &format!("{action}: pull request #{pr} finding {number}, pass {pass}, by {by}; {first} ({kind})"),
    );
    page.raw(2, "evidence", why);
}

/// A finding decision with its reviewer and retained evidence.
fn finding_evidence(
    page: &mut Page,
    at: Timestamp,
    kind: crate::history::EventKind,
    (pr, number, pass, by): (crate::state::PrNumber, std::num::NonZeroU32, u32, &AgentName),
    why: &str,
) {
    entry(
        page,
        at,
        &format!("{kind}: pull request #{pr} finding {number}, pass {pass}, by {by}"),
    );
    page.raw(2, "evidence", why);
}

/// What followed the checks, in words.
fn outcome_text(outcome: &CheckOutcome) -> String {
    match outcome {
        CheckOutcome::SentBack { pass, of } => format!("→ sent back to the team (pass {pass} of {of})"),
        CheckOutcome::AskedHuman { reason, question } => format!(
            "→ the human is asked in questions {question} ({})",
            match reason {
                AskReason::OnlyTheHumanMayAllow => "only the human may allow these issues",
                AskReason::PassesUsed => "the team fixed nothing in the passes the checks allow",
            }
        ),
        CheckOutcome::Allowed => "→ allowed by the human: the reviews go on".to_owned(),
    }
}

/// The channel an answer came through, in words.
const fn channel(via: AnsweredVia) -> &'static str {
    match via {
        AnsweredVia::Command => "command",
        AnsweredVia::SavedFile => "saved file",
        AnsweredVia::Dashboard => "dashboard",
    }
}

/// What a control did, in the past tense.
const fn control_verb(action: ControlAction) -> &'static str {
    match action {
        ControlAction::Stop => "stopped",
        ControlAction::Pause => "paused",
        ControlAction::Unpause => "unpaused",
        ControlAction::Resume => "resumed",
        ControlAction::Say => "said something to",
        ControlAction::Renew => "renewed",
    }
}

/// What a control was aimed at, in words.
fn target_text(target: &Target) -> String {
    match target {
        Target::Team(team) => format!("team {team}"),
        Target::Task(task) => format!("task {task}"),
        Target::Round(round) => format!("round {round}"),
    }
}

#[cfg(test)]
mod tests;
