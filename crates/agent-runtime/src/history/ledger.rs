//! The ledger of the history: one row for every record, in the order the records were written in, and the rounds each
//! belongs to. A record of a run or a team keeps its own tables and the ledger refers to it by its kind and key; an event
//! of a round is kept in the ledger itself, as the JSON of its payload.
//!
//! The row of a record is inserted in the transaction of the record, after its own rows, so the ledger never names a
//! record that is not there, and a record that was written before is not written again: the ledger's key is unique for
//! each kind and team.

use agent_core::history::{Cut, EventRecord, HistoryEvent, MaxTextBytes, Record};
use rusqlite::{OptionalExtension, Transaction, params};

use super::codec::time_text;
use super::error::{RecordKind, WriteError};

/// What a record is in the ledger.
struct Entry {
    /// The `kind` column: the keyword of the record or of its event.
    kind: String,
    /// The `key` column: what makes the record the same record when it is written twice; `None` for an event that can
    /// happen again.
    key: Option<String>,
    /// The `at` column, as the database keeps times.
    at: String,
    /// The team.
    team: String,
    /// The rounds, oldest first.
    rounds: Vec<String>,
    /// The JSON of an event's payload; `None` for the records that have tables of their own.
    payload: Option<String>,
    /// The fields of the payload that were cut, as the `cut` column holds them.
    cut: String,
}

/// The team and rounds of a run that is recorded already, for the records that follow it.
struct RunScope {
    /// The team of the run.
    team: String,
    /// The rounds the run works for, oldest first.
    rounds: Vec<String>,
}

/// The kind a ledger error is told as.
const fn kind_of(record: &Record) -> RecordKind {
    match record {
        Record::Team(_) => RecordKind::Team,
        Record::Round(_) => RecordKind::Round,
        Record::Run(_) => RecordKind::Run,
        Record::Launch(_) => RecordKind::Launch,
        Record::Step(_) => RecordKind::Step,
        Record::RunStopCause { .. } => RecordKind::RunStopCause,
        Record::RunEnd(_) => RecordKind::RunEnd,
        Record::Changes(_) => RecordKind::Changes,
        Record::Snapshot(_) => RecordKind::Snapshot,
        Record::Session(_) => RecordKind::Session,
        Record::Event(_) => RecordKind::Event,
    }
}

/// The error of an SQL statement of the ledger, for `record`.
fn sql(record: RecordKind) -> impl Fn(rusqlite::Error) -> WriteError {
    move |source| WriteError::Sqlite { record, source }
}

/// Enters `record` in the ledger in `tx`, unless it is there already.
///
/// # Errors
/// [`WriteError`]: the record of a run whose start is not recorded, an event that cannot be turned into JSON, or a
/// refusal of the database.
pub(super) fn append(tx: &Transaction<'_>, record: &Record, limit: MaxTextBytes) -> Result<(), WriteError> {
    // A snapshot has a table of its own and is not an event of the ledger.
    if let Record::Snapshot(_) = record {
        return Ok(());
    }
    let kind = kind_of(record);
    let entry = entry_of(tx, record, limit)?;
    check_rounds(tx, &entry.team, &entry.rounds, kind)?;
    let added = tx
        .execute(
            "INSERT INTO history_records (kind, key, at, team, payload, cut) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (kind, team, key) WHERE key IS NOT NULL DO NOTHING",
            params![entry.kind, entry.key, entry.at, entry.team, entry.payload, entry.cut],
        )
        .map_err(sql(kind))?;
    if added == 0 {
        return Ok(());
    }
    let sequence = tx.last_insert_rowid();
    if let Record::RunEnd(end) = record {
        tx.execute(
            "UPDATE history_records SET at = ?1 WHERE kind IN ('changes', 'run_stop_cause') AND key = ?2 AND team = ?3",
            params![&entry.at, end.run.as_str(), &entry.team],
        )
        .map_err(sql(kind))?;
    }
    for (index, round) in entry.rounds.iter().enumerate() {
        let position = u32::try_from(index + 1).map_err(|source| WriteError::Number { record: kind, source })?;
        tx.execute(
            "INSERT INTO history_record_rounds (sequence, position, round) VALUES (?1, ?2, ?3)",
            params![sequence, position, round],
        )
        .map_err(sql(kind))?;
    }
    Ok(())
}

/// Checks that none of `rounds` is recorded as belonging to a team other than `team`.
fn check_rounds(tx: &Transaction<'_>, team: &str, rounds: &[String], kind: RecordKind) -> Result<(), WriteError> {
    for round in rounds {
        let owner: Option<String> = tx
            .query_row(
                "SELECT COALESCE(\
                     (SELECT team FROM rounds WHERE round = ?1),\
                     (SELECT r.team FROM history_record_rounds AS l \
                      JOIN history_records AS r ON r.sequence = l.sequence \
                      WHERE l.round = ?1 ORDER BY l.sequence LIMIT 1)\
                 )",
                [round],
                |row| row.get(0),
            )
            .map_err(sql(kind))?;
        if owner.as_deref().is_some_and(|owner| owner != team) {
            return Err(WriteError::Rule {
                record: kind,
                rule: "a record cannot belong to a round of another team",
            });
        }
    }
    Ok(())
}

/// What `record` is in the ledger; for a record of a run, the team and rounds of the run as they were recorded.
fn entry_of(tx: &Transaction<'_>, record: &Record, limit: MaxTextBytes) -> Result<Entry, WriteError> {
    let kind = kind_of(record);
    let plain = |kind: RecordKind, key: String, at: String, team: String, rounds: Vec<String>| Entry {
        kind: kind.to_string(),
        key: Some(key),
        at,
        team,
        rounds,
        payload: None,
        cut: String::new(),
    };
    let of_run = |run: &agent_core::ids::RunId, key: String, at: String| -> Result<Entry, WriteError> {
        let scope = run_scope(tx, run.as_str(), kind)?;
        Ok(plain(kind, key, at, scope.team, scope.rounds))
    };
    match record {
        Record::Team(t) => Ok(plain(
            kind,
            t.team.to_string(),
            time_text(t.at),
            t.team.to_string(),
            Vec::new(),
        )),
        Record::Round(r) => Ok(plain(
            kind,
            r.round.to_string(),
            time_text(r.at),
            r.team.to_string(),
            vec![r.round.to_string()],
        )),
        Record::Run(r) => {
            let rounds = r.rounds.iter().map(ToString::to_string).collect();
            Ok(plain(
                kind,
                r.run.to_string(),
                time_text(r.at),
                r.team.to_string(),
                rounds,
            ))
        }
        Record::Launch(launch) => of_run(&launch.run, launch.run.to_string(), time_text(launch.at)),
        Record::Step(step) => of_run(&step.run, format!("{}/{}", step.run, step.number), time_text(step.at)),
        Record::RunStopCause { run, .. } => of_run(run, run.to_string(), changed_at(tx, run.as_str(), kind)?),
        Record::RunEnd(end) => of_run(&end.run, end.run.to_string(), time_text(end.at)),
        Record::Session(s) => of_run(&s.run, format!("{}/{}", s.run, s.number), time_text(s.at)),
        Record::Changes(c) => of_run(&c.run, c.run.to_string(), changed_at(tx, c.run.as_str(), kind)?),
        Record::Event(event) => event_entry(tx, event, limit),
        Record::Snapshot(_) => Err(WriteError::Rule {
            record: RecordKind::Snapshot,
            rule: "a snapshot has a table of its own and is not entered in the ledger",
        }),
    }
}

/// The rounds of the latest run of `task`; none when the task has no run recorded.
fn rounds_of_task(tx: &Transaction<'_>, task: &str, kind: RecordKind) -> Result<Vec<String>, WriteError> {
    let mut statement = tx
        .prepare(
            "SELECT round FROM run_rounds WHERE run = \
             (SELECT run FROM runs WHERE task = ?1 ORDER BY at DESC, rowid DESC LIMIT 1) ORDER BY position",
        )
        .map_err(sql(kind))?;
    statement
        .query_map(params![task], |row| row.get(0))
        .map_err(sql(kind))?
        .collect::<Result<Vec<String>, _>>()
        .map_err(sql(kind))
}

/// When supplemental records of `run` count as having happened: its end, or its start if no end is recorded.
fn changed_at(tx: &Transaction<'_>, run: &str, kind: RecordKind) -> Result<String, WriteError> {
    tx.query_row(
        "SELECT COALESCE((SELECT at FROM run_ends WHERE run = ?1), (SELECT at FROM runs WHERE run = ?1))",
        params![run],
        |row| row.get::<_, Option<String>>(0),
    )
    .map_err(sql(kind))?
    .ok_or(WriteError::Rule {
        record: kind,
        rule: "a supplemental run record needs the start of the run recorded before it",
    })
}

/// The team and the rounds of the run `run`, which is recorded in `tx` already.
fn run_scope(tx: &Transaction<'_>, run: &str, kind: RecordKind) -> Result<RunScope, WriteError> {
    let team: Option<String> = tx
        .query_row("SELECT team FROM runs WHERE run = ?1", params![run], |row| row.get(0))
        .optional()
        .map_err(sql(kind))?;
    let team = team.ok_or(WriteError::Rule {
        record: kind,
        rule: "a record of a run needs the start of the run recorded before it",
    })?;
    let mut statement = tx
        .prepare("SELECT round FROM run_rounds WHERE run = ?1 ORDER BY position")
        .map_err(sql(kind))?;
    let rounds = statement
        .query_map(params![run], |row| row.get(0))
        .map_err(sql(kind))?
        .collect::<Result<Vec<String>, _>>()
        .map_err(sql(kind))?;
    Ok(RunScope { team, rounds })
}

/// The ledger entry of an event: its payload with the texts cut at `limit`.
fn event_entry(tx: &Transaction<'_>, record: &EventRecord, limit: MaxTextBytes) -> Result<Entry, WriteError> {
    let kind = RecordKind::Event;
    let mut event = record.event.clone();
    let mut cut = Cut::default();
    for (field, text) in event.texts_mut() {
        *text = cut.keep(field, text, limit);
    }
    let payload = serde_json::to_string(&event).map_err(|source| WriteError::Json { record: kind, source })?;
    // A gate runs where no state of rounds is at hand: it belongs to the rounds of the run of its task that waits for it.
    let rounds = match &event {
        HistoryEvent::Gate { task, .. } | HistoryEvent::Lost { task: Some(task), .. } if record.rounds.is_empty() => {
            rounds_of_task(tx, task.as_str(), kind)?
        }
        HistoryEvent::SplitDecision { .. }
        | HistoryEvent::Gate { .. }
        | HistoryEvent::Checked { .. }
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
        | HistoryEvent::PullClosed { .. }
        | HistoryEvent::QuestionAsked { .. }
        | HistoryEvent::QuestionAnswered { .. }
        | HistoryEvent::Controlled { .. }
        | HistoryEvent::Notified { .. }
        | HistoryEvent::SerenaReminded { .. }
        | HistoryEvent::Checkpoint { .. }
        | HistoryEvent::RoundClosed { .. }
        | HistoryEvent::TeamEnded {}
        | HistoryEvent::Lost { .. } => record.rounds.iter().map(ToString::to_string).collect(),
    };
    Ok(Entry {
        kind: event.kind().to_string(),
        key: event.key(),
        at: time_text(record.at),
        team: record.team.to_string(),
        rounds,
        payload: Some(payload),
        cut: cut.to_string(),
    })
}
