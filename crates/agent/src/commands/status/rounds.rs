//! What `agent status` says of a round after its line: where the work of a round that goes on is, when the round started
//! and, once it is closed, how long it took.
//!
//! Where the work is comes from two places: the daemon shows the round (its item, its pull request, its reviews and the
//! runs of its reviewers), and the history says whether a draft pull request is open, which the state does not keep.

use std::collections::{BTreeMap, HashMap, HashSet};

use agent_core::decide::worker_time::{RunSpan, WorkerTime, worker_time};
use agent_core::history::Record;
use agent_core::ids::{RoundId, TaskId};
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::protocol::TeamSummary;
use agent_core::round_work::{DraftPull, RoundWork, draft_pull, round_work};
use agent_core::state::{Round, RoundLife, ShareState, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::history::{Reader, RunRow};
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;

use super::{Activity, StatusError, round_detail, stage_line};
use crate::client::Connection;

/// The seconds of a minute.
const SECONDS_PER_MINUTE: u64 = 60;
/// The minutes of an hour.
const MINUTES_PER_HOUR: u64 = 60;
/// The hours of a day.
const HOURS_PER_DAY: u64 = 24;
/// What the status says when the history cannot tell a draft from local work, before the cause.
const UNREAD: &str = "the history cannot say whether a draft pull request is open";

#[cfg(test)]
mod tests;

/// What the status says of the rounds of one answer of the daemon.
#[derive(Debug)]
pub(super) struct Told {
    /// Tasks named by open rounds, covered by itemless rounds, or holding given shares of their items.
    tasks: HashSet<TaskId>,
    /// What can advance each idle open round.
    waiting: HashMap<RoundId, String>,
    /// Where the work of each round that goes on is.
    works: HashMap<RoundId, RoundWork>,
    /// The findings waiting for independent investigators.
    opinions: HashMap<RoundId, String>,
    /// The zone of the process: the times are local.
    zone: Zone,
    /// Why the history could not say whether a draft is open, when it could not: one line, naming the cause.
    unread: Option<String>,
    /// Why the runs of a round could not be read for its worker time: one line, naming the first such round. Set only
    /// when the history reads, because an unreadable history adds nothing (its draft line says why).
    runs_unread: Option<String>,
    /// The worker time of each open round that has coding run time; a round without any has no entry.
    worker_time: HashMap<RoundId, WorkerTime>,
    /// The newest stage check results of each open round that has any, as one line.
    stages: HashMap<RoundId, String>,
}

impl Told {
    /// Whether an open round covers `task`, including itemless rounds and given shares.
    pub(super) fn contains(&self, task: &TaskId) -> bool {
        self.tasks.contains(task)
    }

    /// What follows the line of `round`.
    pub(super) fn of(&self, round: &Round) -> String {
        let mut suffix = suffix(round, self.works.get(round.id()).copied(), self.zone);
        if let Some(waiting) = self.waiting.get(round.id()) {
            suffix.push_str(", waits for ");
            suffix.push_str(&self.zone.stamp_waiting(waiting));
        }
        let line = match self.opinions.get(round.id()) {
            Some(opinions) => format!("{suffix}{opinions}"),
            None => suffix,
        };
        let line = match self.worker_time.get(round.id()).and_then(WorkerTime::text) {
            Some(text) => format!("{line}, {text}"),
            None => line,
        };
        match self.stages.get(round.id()) {
            Some(stages) => format!("{line}\n    {stages}"),
            None => line,
        }
    }

    /// The lines that say why a draft cannot be told from local work and why a round's worker time is left out, or
    /// nothing when both were read. The draft's line comes first.
    pub(super) fn unread(&self) -> String {
        let mut text = self.unread.clone().unwrap_or_default();
        if let Some(runs) = &self.runs_unread {
            text.push_str(runs);
        }
        text
    }
}

/// The history of a home, asked whether the rounds have a draft open.
#[derive(Debug)]
enum Drafts {
    /// The history was opened.
    Read(Reader),
    /// The history could not be opened: the cause, with its chain.
    Unread(String),
}

impl Drafts {
    /// The history of `home`.
    fn open(home: &Home) -> Self {
        match Reader::open(&home.history_file()) {
            Ok(reader) => Self::Read(reader),
            Err(error) => Self::Unread(error_chain(&error)),
        }
    }

    /// Whether `round` has a draft open, or why that cannot be told.
    fn of(&self, round: &RoundId) -> Result<DraftPull, String> {
        let reader = match self {
            Self::Read(reader) => reader,
            Self::Unread(cause) => return Err(cause.clone()),
        };
        let records = reader.round_records(round).map_err(|error| error_chain(&error))?;
        Ok(draft_pull(records.iter().filter_map(|record| match &record.record {
            Record::Event(event) => Some(&event.event),
            Record::Team(_)
            | Record::Round(_)
            | Record::Run(_)
            | Record::Launch(_)
            | Record::Step(_)
            | Record::RunStopCause { .. }
            | Record::RunEnd(_)
            | Record::Changes(_)
            | Record::Snapshot(_)
            | Record::Session(_) => None,
        })))
    }
}

impl Drafts {
    /// The runs of `round` as spans for its worker time, or why they cannot be read. Without a history there are no
    /// runs to count, and the draft line already says why the history is unreadable.
    fn spans(&self, round: &RoundId) -> Result<Vec<RunSpan>, String> {
        let reader = match self {
            Self::Read(reader) => reader,
            Self::Unread(_) => return Ok(Vec::new()),
        };
        let runs = reader.runs_of_round(round).map_err(|error| error_chain(&error))?;
        Ok(runs.iter().map(RunRow::span).collect())
    }
}

/// Asks the daemon about every round of `teams` that goes on, or about every round when `with_closed` is set, and the
/// history of the home of `activity` about the drafts of the rounds that go on. A history that cannot be read stops
/// nothing: the rounds whose draft it would tell say that they cannot tell, and [`Told::unread`] says why. Closed
/// rounds contribute only their stage check results.
///
/// # Errors
/// [`StatusError`] when the daemon cannot be asked or answers with something else than the round, or when the clock
/// cannot give the time the runs still going are measured at ([`StatusError::Clock`]).
pub(super) async fn told(
    connection: &mut Connection,
    activity: &Activity,
    teams: &[TeamSummary],
    with_closed: bool,
) -> Result<Told, StatusError> {
    let mut told = Told {
        tasks: given_tasks(teams),
        waiting: HashMap::new(),
        works: HashMap::new(),
        opinions: HashMap::new(),
        zone: activity.zone,
        unread: None,
        runs_unread: None,
        worker_time: HashMap::new(),
        stages: HashMap::new(),
    };
    let listed_rounds = teams
        .iter()
        .flat_map(|team| &team.rounds)
        .filter(|round| with_closed || *round.life() == RoundLife::Open);
    // The status of every listed task, so a round's wait line is kept only when the listing agrees with it.
    let listed: HashMap<TaskId, TaskStatus> = teams
        .iter()
        .flat_map(|team| &team.members)
        .map(|member| (member.task.clone(), member.status))
        .collect();
    let mut drafts: Option<Drafts> = None;
    // The first round whose runs cannot be read, kept apart from the draft's line and told once after the loop.
    let mut first_runs_unread: Option<String> = None;
    for round in listed_rounds {
        let detail = round_detail(connection, round.id().clone()).await?;
        if !detail.stages.is_empty() {
            told.stages.insert(round.id().clone(), stage_line(&detail.stages));
        }
        if *round.life() != RoundLife::Open {
            continue;
        }
        told.tasks.extend(detail.tasks.iter().map(|task| task.task.clone()));
        if let Some(waiting) = &detail.waiting
            && statuses_agree(&detail.statuses, &listed)
        {
            told.waiting.insert(round.id().clone(), waiting.clone());
        }
        let history = drafts.get_or_insert_with(|| Drafts::open(&activity.home));
        let draft = history.of(round.id()).unwrap_or_else(|cause| {
            told.unread.get_or_insert(format!("{UNREAD}: {cause}\n"));
            DraftPull::Unknown
        });
        match history.spans(round.id()) {
            Ok(spans) => {
                let now = Timestamp::now(&activity.clock).map_err(StatusError::Clock)?;
                let time = worker_time(&spans, now);
                if time.text().is_some() {
                    told.worker_time.insert(round.id().clone(), time);
                }
            }
            Err(cause) => {
                first_runs_unread.get_or_insert_with(|| {
                    format!(
                        "the runs of round {} cannot be read, so its worker time is left out: {cause}\n",
                        round.id()
                    )
                });
            }
        }
        if let Some(work) = round_work(&detail, draft) {
            told.works.insert(round.id().clone(), work);
            told.opinions
                .insert(round.id().clone(), opinion_waits(&detail, activity.zone));
        }
    }
    // An unreadable history adds nothing: when the draft history could not be read, its line says why and the
    // worker-time line is left out.
    if told.unread.is_none() {
        told.runs_unread = first_runs_unread;
    }
    Ok(told)
}

/// Whether every task of a round's reply has, in the listing, the status the round was shown with: the two replies are
/// made at different moments and can disagree. A task the listing does not name counts as agreeing, and an empty map
/// (an older daemon's reply) agrees with everything.
fn statuses_agree(statuses: &BTreeMap<TaskId, TaskStatus>, listed: &HashMap<TaskId, TaskStatus>) -> bool {
    statuses
        .iter()
        .all(|(task, status)| listed.get(task).is_none_or(|listed| listed == status))
}

/// Tasks covered by itemless open rounds or holding given shares of items in open rounds.
fn given_tasks(teams: &[TeamSummary]) -> HashSet<TaskId> {
    let mut tasks = HashSet::new();
    for team in teams {
        if team
            .rounds
            .iter()
            .any(|round| *round.life() == RoundLife::Open && round.item().is_none())
        {
            tasks.extend(
                team.members
                    .iter()
                    .filter(|member| member.role != Role::Reviewer)
                    .map(|member| member.task.clone()),
            );
        }
        let items: HashSet<_> = team
            .rounds
            .iter()
            .filter(|round| *round.life() == RoundLife::Open)
            .filter_map(Round::item)
            .collect();
        for share in &team.shares {
            if items.contains(&share.id().item())
                && let ShareState::Given { task, .. } = share.state()
            {
                tasks.insert(task.clone());
            }
        }
    }
    tasks
}

/// What follows the line of `round`: where its work is, when it started in the local time `zone` gives and, for a
/// round that is closed, how long it took.
fn suffix(round: &Round, work: Option<RoundWork>, zone: Zone) -> String {
    let work = work.map_or_else(String::new, |work| format!(", {work}"));
    let opened = round.opened_at();
    let started = format!("started {}", zone.stamp_minute(opened));
    let length = match round.life() {
        RoundLife::Open => String::new(),
        RoundLife::Closed { at, .. } => {
            // A round is never closed before it was opened: the state refuses it when it is read.
            let seconds = u64::try_from((at.as_utc() - opened.as_utc()).whole_seconds()).unwrap_or_default();
            format!(", took {}", took(seconds))
        }
    };
    format!("{work}  {started}{length}")
}

/// `seconds` as a length of time for a reader: days, hours and minutes, or seconds under a minute.
fn took(seconds: u64) -> String {
    let minutes = seconds / SECONDS_PER_MINUTE;
    let hours = minutes / MINUTES_PER_HOUR;
    let days = hours / HOURS_PER_DAY;
    let (hour, minute) = (hours % HOURS_PER_DAY, minutes % MINUTES_PER_HOUR);
    if days > 0 {
        format!("{days}d {hour:02}h {minute:02}m")
    } else if hours > 0 {
        format!("{hours}h {minute:02}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

/// Describes each unanswered opinion independently of the round's general work label.
fn opinion_waits(detail: &agent_core::protocol::RoundDetail, zone: Zone) -> String {
    use agent_core::state::OpinionStage;
    let mut text = String::new();
    for (number, opinion) in &detail.opinions {
        let description = match &opinion.stage {
            OpinionStage::Waiting => format!("finding {number} waits for a free independent investigator"),
            OpinionStage::Assigned { investigator, .. } => {
                let since = detail
                    .opinion_attempts
                    .get(number)
                    .and_then(|attempts| attempts.last())
                    .and_then(|attempt| attempt.asked_at);
                let time = match since {
                    Some(at) => {
                        format!("since {}", zone.stamp_minute(at))
                    }
                    None => "(assignment time unavailable)".to_owned(),
                };
                format!("finding {number} waits for {investigator}’s second opinion {time}")
            }
            OpinionStage::Reported { .. } => continue,
        };
        text.push_str("; ");
        text.push_str(&description);
    }
    text
}
