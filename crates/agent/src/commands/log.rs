//! `agent log`: tell the story of a round or a team from the history database, which is read directly: no daemon is asked.

pub(crate) mod calls;
pub(crate) mod follow;
pub(crate) mod models;
pub(crate) mod reminders;
pub(crate) mod rows;
pub(crate) mod steps;
pub(crate) mod through;

#[cfg(test)]
mod tests;
mod timeline;
pub(crate) mod views;
mod wait;

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

use agent_core::history::{Record, SequencedRecord};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::local_time::{TypedTimeError, Zone};
use agent_core::protocol::{FailureKind, ViewFormat};
use agent_core::state::InvalidTimestamp;
use agent_core::story::{
    RunExit, RunFacts, Selection, StoryOptions, StoryStop, json_lines, render_with_facts, try_json_lines,
    try_render_with_facts,
};
use agent_runtime::history::{ReadError, Reader};

use crate::client::ClientError;

/// The exit status of `agent log` when the round or team asked for is not in the history.
pub(crate) const UNKNOWN_ID_EXIT: u8 = 3;

/// How many bytes of history records one bounded view may read per byte of its answer budget.
const RECORD_READ_FACTOR: usize = 4;

/// The least number of bytes of history records one bounded view may read, so a small budget still reads a small history.
const MIN_RECORD_READ_BYTES: usize = 64 << 10;

/// How the records are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// The story, as text.
    Text(StoryOptions),
    /// The records, one JSON object a line.
    Json,
}

/// How `format` prints a view sent to the daemon.
pub(crate) fn view_format(format: Format) -> ViewFormat {
    match format {
        Format::Text(StoryOptions { prompts, steps }) => ViewFormat::Text { prompts, steps },
        Format::Json => ViewFormat::Json,
    }
}

/// How the daemon prints a view's format.
pub(crate) fn print_format(format: ViewFormat) -> Format {
    match format {
        ViewFormat::Text { prompts, steps } => Format::Text(StoryOptions { prompts, steps }),
        ViewFormat::Json => Format::Json,
    }
}

/// What `agent log` is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogRequest {
    /// What to tell.
    pub(crate) selection: Selection,
    /// How to print it.
    pub(crate) format: Format,
}

/// Why `agent log` failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LogError {
    /// The timer for following could not be started.
    #[error("cannot start log following")]
    FollowRuntime(#[source] std::io::Error),

    /// Neither a round nor a team was named.
    #[error("name a round (--round round-...) or a team (--team team-...)")]
    NoSubject,
    /// Both a round and a team were named.
    #[error("name a round or a team, not both")]
    TwoSubjects,
    /// The history cannot be read.
    #[error("cannot read the history")]
    Read(#[from] ReadError),
    /// The history cannot be read through the daemon.
    #[error("cannot read the history through the daemon")]
    Daemon(#[from] crate::client::ClientError),
    /// The daemon answered with a row that breaks the history's rules.
    #[error("the daemon's history answer is not valid")]
    InvalidHistory(#[from] agent_core::log::InvalidLogEntry),
    /// The daemon answered a history request with another reply.
    #[error("the daemon answered with a {0} reply")]
    UnexpectedReply(&'static str),
    /// The daemon's history answer stopped at a run whose metadata did not fit the answer budget.
    #[error("history steps left out past the answer budget at run {0}")]
    HistoryCut(RunId),
    /// A supervisor without a local history asked for a view that is read from the file; the row form example.
    #[error("no local history.db; read the rows through the daemon, for example `{0}`")]
    NoLocalHistory(String),
    /// The history has no such round.
    #[error("the history has no round {round}")]
    UnknownRound {
        /// The round.
        round: RoundId,
    },
    /// The history has no such team.
    #[error("the history has no team {team}")]
    UnknownTeam {
        /// The team.
        team: TeamId,
    },
    /// The history has no run of this task, so the team a `--show` view is about cannot be found.
    #[error("no run of task {task} in the history")]
    UnknownTask {
        /// The task.
        task: TaskId,
    },
    /// A time given for `flag` cannot be read: it is RFC 3339 with its zone, or a date and a time of the zone printed.
    #[error("{flag} needs a time: RFC 3339 with its zone, or a date and a time such as 2026-11-21 17:29")]
    Time {
        /// The flag the time was given for.
        flag: &'static str,
        /// Why the text is not a time.
        #[source]
        source: TypedTimeError,
    },
    /// The story cannot be written.
    #[error("cannot write the story")]
    Output(#[source] std::io::Error),
    /// `--reminders` is given with a scope, a row filter or a format that it does not take.
    #[error("--reminders takes no round, team, row filter or format: it counts the reminders of the last --days days")]
    RemindersAlone,
    /// The clock of this machine shows a year that a time cannot have.
    #[error("the clock of this machine is outside the years 0000 to 9999")]
    Clock(#[from] InvalidTimestamp),
    /// The selected model-profile days exceed the supported calendar.
    #[error("model profile day range is outside the supported calendar")]
    ModelsRange,
    /// The current local date could not be decoded.
    #[error("cannot read the local date for model profiles")]
    ModelsLocalTime(#[source] time::error::Parse),
    /// The view would exceed the answer budget; the request must name a narrower form.
    #[error(
        "the view is larger than 4 MiB; narrow it: a --round instead of a --team, --no-steps, or the rows \
         (agent log --team T -n 50)"
    )]
    TooLarge,
    /// A `--show` view would exceed the answer budget; the request must name a narrower form.
    #[error(
        "the view is larger than 4 MiB; narrow it: a --round or --task instead of a --team, or the rows \
         (agent log --team T -n 50)"
    )]
    ShowTooLarge,
    /// The history records of the view exceed the read budget; the request must name a narrower form.
    #[error(
        "the history records of this view are too large; narrow it: a --round instead of a --team, or the rows \
         (agent log --team T -n 50)"
    )]
    RecordsTooLarge,
    /// The caller cancelled the history read.
    #[error("history read cancelled")]
    Cancelled,
}

impl LogError {
    /// The failure of a supervisor without a local history that asked for a local-only view, naming a row form.
    pub(crate) fn missing_local_history(round: Option<&RoundId>, team: Option<&TeamId>) -> Self {
        let (flag, id) = match (team, round) {
            (Some(id), _) => ("--team", id.to_string()),
            (None, Some(id)) => ("--round", id.to_string()),
            (None, None) => ("--team", "TEAM (or --task TASK)".to_owned()),
        };
        Self::NoLocalHistory(format!("agent log {flag} {id} -n 50"))
    }
    /// The exit status of the command for this failure: its own for an ID the history does not know.
    pub(crate) const fn exit_code(&self) -> u8 {
        match self {
            Self::UnknownRound { .. } | Self::UnknownTeam { .. } | Self::UnknownTask { .. } => UNKNOWN_ID_EXIT,
            // A view the daemon refused because the round or team is not in its history exits as the file would.
            Self::Daemon(ClientError::Refused(failure)) if matches!(failure.kind, FailureKind::NotFound) => {
                UNKNOWN_ID_EXIT
            }
            Self::NoSubject
            | Self::TwoSubjects
            | Self::Read(_)
            | Self::Daemon(_)
            | Self::InvalidHistory(_)
            | Self::UnexpectedReply(_)
            | Self::HistoryCut(_)
            | Self::NoLocalHistory(_)
            | Self::Output(_)
            | Self::FollowRuntime(_)
            | Self::RemindersAlone
            | Self::Clock(_)
            | Self::ModelsRange
            | Self::ModelsLocalTime(_)
            | Self::TooLarge
            | Self::ShowTooLarge
            | Self::RecordsTooLarge
            | Self::Cancelled
            | Self::Time { .. } => 1,
        }
    }
}

impl LogRequest {
    /// The request of a command line: one of `round` and `team`, and how to format it.
    ///
    /// # Errors
    /// [`LogError::NoSubject`] or [`LogError::TwoSubjects`] unless exactly one is given.
    pub(crate) fn new(round: Option<RoundId>, team: Option<TeamId>, format: Format) -> Result<Self, LogError> {
        let selection = match (round, team) {
            (Some(round), None) => Selection::Round(round),
            (None, Some(team)) => Selection::Team(team),
            (None, None) => return Err(LogError::NoSubject),
            (Some(_), Some(_)) => return Err(LogError::TwoSubjects),
        };
        Ok(Self { selection, format })
    }
}

/// Prints what `request` asks of the history in `history`, its times in the RFC 3339 form of the files.
///
/// # Errors
/// As [`log_in`].
#[cfg(test)]
pub(crate) fn log(history: &Path, request: &LogRequest, out: &mut impl Write) -> Result<(), LogError> {
    log_in(history, request, Zone::Utc, out)
}

/// Prints what `request` asks of the history in `history`, with every time in `zone`.
///
/// # Errors
/// [`LogError::Read`] when the history cannot be read, [`LogError::UnknownRound`] or [`LogError::UnknownTeam`] when it
/// has no record of what is asked for, [`LogError::Output`] when `out` refuses the text.
pub(crate) fn log_in(history: &Path, request: &LogRequest, zone: Zone, out: &mut impl Write) -> Result<(), LogError> {
    let reader = Reader::open(history)?;
    log_from_reader(&reader, request, zone, out)
}

/// Prints what `request` asks of `reader`, with every time in `zone`.
///
/// # Errors
/// [`LogError::Read`] when the history cannot be read, [`LogError::UnknownRound`] or [`LogError::UnknownTeam`] when it
/// has no record of what is asked for, [`LogError::Output`] when `out` refuses the text.
pub(crate) fn log_from_reader(
    reader: &Reader,
    request: &LogRequest,
    zone: Zone,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let records = match &request.selection {
        Selection::Round(round) => reader.round_records(round)?,
        Selection::Team(team) => reader.team_records(team)?,
    };
    if records.is_empty() {
        return Err(match &request.selection {
            Selection::Round(round) => LogError::UnknownRound { round: round.clone() },
            Selection::Team(team) => LogError::UnknownTeam { team: team.clone() },
        });
    }
    let text = match request.format {
        Format::Text(options) => {
            let facts = facts_of_ended(reader, &records)?;
            render_with_facts(&records, &request.selection, options, zone, &facts)
        }
        Format::Json => json_lines(&records, &request.selection)
            .into_iter()
            .fold(String::new(), |mut text, line| {
                text.push_str(&line);
                text.push('\n');
                text
            }),
    };
    out.write_all(text.as_bytes()).map_err(LogError::Output)?;
    out.flush().map_err(LogError::Output)
}

/// Prints what `request` asks of `reader` within `max_bytes`, stopping when `cancelled` returns true.
///
/// # Errors
/// As [`log_from_reader`], and [`LogError::TooLarge`], [`LogError::RecordsTooLarge`] or [`LogError::Cancelled`] when
/// the read stops early.
pub(crate) fn log_from_reader_within(
    reader: &Reader,
    request: &LogRequest,
    zone: Zone,
    max_bytes: usize,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<String, LogError> {
    let record_limit = max_bytes.saturating_mul(RECORD_READ_FACTOR).max(MIN_RECORD_READ_BYTES);
    let records = reader
        .records_within(&request.selection, record_limit, &cancelled)
        .map_err(|error| match error {
            ReadError::TooLarge { .. } => LogError::RecordsTooLarge,
            ReadError::Cancelled => LogError::Cancelled,
            error => LogError::Read(error),
        })?;
    if records.is_empty() {
        return Err(match &request.selection {
            Selection::Round(round) => LogError::UnknownRound { round: round.clone() },
            Selection::Team(team) => LogError::UnknownTeam { team: team.clone() },
        });
    }
    let stopped = |stop: StoryStop| match stop {
        StoryStop::TooLarge => LogError::TooLarge,
        StoryStop::Cancelled => LogError::Cancelled,
    };
    match request.format {
        Format::Text(options) => try_render_with_facts(
            &records,
            &request.selection,
            options,
            zone,
            &facts_of_ended(reader, &records)?,
            max_bytes,
            cancelled,
        )
        .map_err(stopped),
        Format::Json => try_json_lines(&records, &request.selection, max_bytes, cancelled).map_err(stopped),
    }
}

/// The usage and the exit of every run of `records` that ended, each read in one call. A history without them has none.
///
/// # Errors
/// [`LogError::Read`] when the usage or the exits cannot be read.
fn facts_of_ended(reader: &Reader, records: &[SequencedRecord]) -> Result<RunFacts, LogError> {
    let runs: BTreeSet<RunId> = records
        .iter()
        .filter_map(|stored| {
            if let Record::RunEnd(end) = &stored.record {
                Some(end.run.clone())
            } else {
                None
            }
        })
        .collect();
    let runs: Vec<RunId> = runs.into_iter().collect();
    let exits = reader
        .run_exits(&runs)?
        .into_iter()
        .map(|(run, exit)| (run, RunExit::from(exit)))
        .collect();
    Ok(RunFacts {
        usage: reader.run_usages(&runs)?,
        exits,
    })
}
