//! The records of a team or a round in the order they were written in, read through the ledger.
//!
//! A history made before the ledger has none: [`prepare`] gives a read-only connection to such a file two temporary views
//! with the shape of the ledger, built from the same SQL as the migration that makes it, so a story reads an old file as
//! it would read the file after the migration, and the file is not changed.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::str::FromStr;

use agent_core::history::{Cut, EventKind, EventRecord, HistoryEvent, Record, RunSession, RunStart, SequencedRecord};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::UnknownKeyword;
use agent_core::state::{SessionId, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    Limit, ReadError, Row_, Stored, check_sql, count, query, read_changes, read_end, read_end_at, read_launch,
    read_round, read_run_start, read_step, read_team, take,
};
use crate::history::codec::parse_time;
use crate::history::error::RecordKind;
use crate::history::schema::{LEDGER_VERSION, SESSIONS_VERSION, ledger_links, ledger_records};

#[cfg(test)]
mod tests;

/// The fields of an event's payload that can be cut.
const EVENT_CUTS: &[&str] = &[
    "issues", "title", "body", "report", "findings", "text", "detail", "why", "reason", "meant", "done", "left",
];

/// SQL prefix that sums the payload bytes of the ledger rows a `WHERE` filter selects.
const PAYLOAD_BYTES: &str =
    "SELECT COALESCE(SUM(COALESCE(octet_length(h.payload), 0)), 0) FROM history_records AS h WHERE ";

/// What a row of the ledger is of.
enum LedgerKind {
    /// A record that has tables of its own.
    Record(RecordKind),
    /// An event, kept in the ledger.
    Event(EventKind),
}

impl FromStr for LedgerKind {
    type Err = UnknownKeyword;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // The two sets of keywords share a column: a text that is no event is read as a record, and its error is the
        // one reported.
        EventKind::from_str(text)
            .map(Self::Event)
            .or_else(|_| RecordKind::from_str(text).map(Self::Record))
    }
}

/// Makes the ledger readable on `connection`, a database of `version`: a database of the ledger's version has it; an
/// older one gets it as two temporary views, which live as long as the connection and change nothing in the file.
///
/// # Errors
/// What SQLite says when the views cannot be made.
pub(super) fn prepare(connection: &Connection, version: u32) -> Result<(), rusqlite::Error> {
    if version >= LEDGER_VERSION {
        return Ok(());
    }
    let sql = if version >= SESSIONS_VERSION {
        concat!(
            "CREATE TEMP VIEW history_records AS SELECT row_number() OVER (ORDER BY at, rank, key) AS sequence, \
             kind, key, at, team, NULL AS payload, '' AS cut FROM (",
            ledger_records!(with_sessions),
            "); CREATE TEMP VIEW history_record_rounds AS ",
            ledger_links!(),
            ";"
        )
    } else {
        concat!(
            "CREATE TEMP VIEW history_records AS SELECT row_number() OVER (ORDER BY at, rank, key) AS sequence, \
             kind, key, at, team, NULL AS payload, '' AS cut FROM (",
            ledger_records!(without_sessions),
            "); CREATE TEMP VIEW history_record_rounds AS ",
            ledger_links!(),
            ";"
        )
    };
    connection.execute_batch(sql)
}

/// A row of the ledger as the database has it, with the rounds it is linked to.
struct Raw {
    /// The place in the order of writes.
    sequence: i64,
    /// The `kind` column.
    kind: String,
    /// The `key` column.
    key: Option<String>,
    /// The `at` column.
    at: String,
    /// The `team` column.
    team: String,
    /// The `payload` column.
    payload: Option<String>,
    /// The `cut` column.
    cut: String,
    /// The rounds of the links, in their order.
    rounds: Vec<String>,
}

/// The columns of a row of the ledger with one of its links; the rows of a record are together and its links are in
/// order.
const SELECT: &str = "SELECT h.sequence, h.kind, h.key, h.at, h.team, h.payload, h.cut, r.round \
     FROM history_records AS h LEFT JOIN history_record_rounds AS r ON r.sequence = h.sequence";

/// Every record of `team` in write order, bounded by `limit` (bytes and cancel probe) when given.
///
/// # Errors
/// [`ReadError`]: a query fails, a row is invalid, or a bounded read stops early.
pub(super) fn team_records(
    snapshot: &Transaction<'_>,
    team: &TeamId,
    limit: Limit<'_>,
) -> Result<Vec<SequencedRecord>, ReadError> {
    let sql = format!("{SELECT} WHERE h.team = ?1 ORDER BY h.sequence, r.position");
    let payload_sql = format!("{PAYLOAD_BYTES}h.team = ?1");
    check_sql(snapshot, "history_records", &payload_sql, params![team.as_str()], limit)?;
    decode_all(snapshot, &sql, params![team.as_str()], limit)
}

/// The run records of `task`, newest first: at most `limit` of those whose sequence is below `before`, or of all of
/// them when `before` is `None`. Only the records asked for are decoded: the keys of the runs select them in the ledger.
///
/// # Errors
/// [`ReadError`]: a query fails, or a row is not what the ledger says it is.
pub(super) fn task_run_records(
    snapshot: &Transaction<'_>,
    task: &TaskId,
    before: Option<u64>,
    limit: NonZeroUsize,
) -> Result<Vec<SequencedRecord>, ReadError> {
    // A sequence the ledger stores as an integer; a cursor past its largest value is past every record, so it asks for
    // all of them.
    let before = before.map_or(i64::MAX, |sequence| i64::try_from(sequence).unwrap_or(i64::MAX));
    let sql = format!(
        "{SELECT} WHERE h.sequence IN (SELECT hk.sequence FROM history_records AS hk \
         JOIN runs ON runs.run = hk.key \
         WHERE hk.kind = ?1 AND runs.task = ?2 AND hk.sequence < ?3 \
         ORDER BY hk.sequence DESC LIMIT {limit}) \
         ORDER BY h.sequence DESC, r.position",
        limit = limit.get(),
    );
    decode_all(
        snapshot,
        &sql,
        params![RecordKind::Run.to_string(), task.as_str(), before],
        None,
    )
}

/// Every record of `round` and the start of its team in write order, bounded by `limit` when given; none when no
/// record is linked to the round.
///
/// # Errors
/// [`ReadError`]: a query fails, a row is invalid, or a bounded read stops early.
pub(super) fn round_records(
    snapshot: &Transaction<'_>,
    round: &RoundId,
    limit: Limit<'_>,
) -> Result<Vec<SequencedRecord>, ReadError> {
    let sql = format!(
        "{SELECT} WHERE h.sequence IN (SELECT sequence FROM history_record_rounds WHERE round = ?1) \
         OR (h.kind = ?2 AND h.team = (SELECT hr.team FROM history_records AS hr \
             JOIN history_record_rounds AS rr ON rr.sequence = hr.sequence WHERE rr.round = ?1 LIMIT 1)) \
         ORDER BY h.sequence, r.position"
    );
    let filter = "h.sequence IN (SELECT sequence FROM history_record_rounds WHERE round = ?1) \
         OR (h.kind = ?2 AND h.team = (SELECT hr.team FROM history_records AS hr \
             JOIN history_record_rounds AS rr ON rr.sequence = hr.sequence WHERE rr.round = ?1 LIMIT 1))";
    let payload_sql = format!("{PAYLOAD_BYTES}{filter}");
    let arguments = params![round.as_str(), RecordKind::Team.to_string()];
    check_sql(snapshot, "history_records", &payload_sql, arguments, limit)?;
    let found = decode_all(
        snapshot,
        &sql,
        params![round.as_str(), RecordKind::Team.to_string()],
        limit,
    )?;
    // A round with no record linked to it is no round: the start of a team alone is not its story.
    if found.iter().all(|stored| stored.rounds.is_empty()) {
        return Ok(Vec::new());
    }
    Ok(found)
}

/// The rows `sql` gives, folded into one [`Raw`] for each record and decoded, bounded by `limit` when given.
fn decode_all(
    snapshot: &Transaction<'_>,
    sql: &str,
    arguments: impl rusqlite::Params,
    limit: Limit<'_>,
) -> Result<Vec<SequencedRecord>, ReadError> {
    let table = "history_records";
    let mut statement = snapshot.prepare(sql).map_err(query(table))?;
    let mut rows = statement.query(arguments).map_err(query(table))?;
    let mut found: Vec<Raw> = Vec::new();
    while let Some(row) = rows.next().map_err(query(table))? {
        if limit.is_some_and(|bound| (bound.probe)()) {
            return Err(ReadError::Cancelled);
        }
        let sequence: i64 = row.get(0).map_err(query(table))?;
        let round: Option<String> = row.get(7).map_err(query(table))?;
        if let Some(last) = found.last_mut().filter(|last| last.sequence == sequence) {
            let bytes = round.as_ref().map_or(0, String::len);
            take(limit, bytes)?;
            last.rounds.extend(round);
            continue;
        }
        let raw = Raw {
            sequence,
            kind: row.get(1).map_err(query(table))?,
            key: row.get(2).map_err(query(table))?,
            at: row.get(3).map_err(query(table))?,
            team: row.get(4).map_err(query(table))?,
            payload: row.get(5).map_err(query(table))?,
            cut: row.get(6).map_err(query(table))?,
            rounds: round.into_iter().collect(),
        };
        let bytes = 64
            + raw.kind.len()
            + raw.key.as_ref().map_or(0, String::len)
            + raw.at.len()
            + raw.team.len()
            + raw.payload.as_ref().map_or(0, String::len)
            + raw.cut.len()
            + raw.rounds.iter().map(String::len).sum::<usize>();
        take(limit, bytes)?;
        found.push(raw);
    }
    let mut caches = Caches {
        bound: limit,
        ..Caches::default()
    };
    let mut records = Vec::new();
    for raw in &found {
        if limit.is_some_and(|bound| (bound.probe)()) {
            return Err(ReadError::Cancelled);
        }
        records.push(decode(snapshot, raw, &mut caches)?);
    }
    Ok(records)
}

/// Per-query caches used while decoding a sequence of ledger rows in linear time.
#[derive(Default)]
struct Caches<'a> {
    /// The starts of the runs read so far.
    runs: HashMap<RunId, Stored<RunStart>>,
    /// `(team, round)` pairs already verified to belong to `team`.
    rounds: HashSet<(String, String)>,
    /// The budget and cancellation probe of the read.
    bound: Limit<'a>,
}

/// The record a row of the ledger stands for.
fn decode(snapshot: &Transaction<'_>, raw: &Raw, caches: &mut Caches<'_>) -> Result<SequencedRecord, ReadError> {
    let here = Row_::of("history_records", raw.sequence.to_string());
    let at = here.value("at", parse_time(&raw.at))?;
    let team = here.value("team", TeamId::from_str(&raw.team))?;
    let rounds = raw
        .rounds
        .iter()
        .map(|round| here.value("round", RoundId::from_str(round)))
        .collect::<Result<Vec<_>, _>>()?;
    check_round_owners(
        snapshot,
        &here,
        &raw.team,
        &raw.rounds,
        &mut caches.rounds,
        caches.bound,
    )?;
    let sequence = here.value("sequence", u64::try_from(raw.sequence))?;
    let kind = here.value("kind", LedgerKind::from_str(&raw.kind))?;
    let (record, cut) = match kind {
        LedgerKind::Event(kind) => {
            let event = event_of(&here, raw, kind)?;
            let cut = here.cut(&raw.cut, EVENT_CUTS)?;
            let record = Record::Event(Box::new(EventRecord {
                at,
                team: team.clone(),
                rounds: rounds.clone(),
                event,
            }));
            (record, cut)
        }
        LedgerKind::Record(kind) => {
            here.absent("payload", raw.payload.as_ref())?;
            record_of(snapshot, &here, (at, &team, &rounds), raw, kind, caches)?
        }
    };
    Ok(SequencedRecord {
        sequence,
        at,
        team,
        rounds,
        record,
        cut,
    })
}

/// Checks that none of `rounds` belongs to a team other than `team` in `rounds` or in the ledger.
fn check_round_owners(
    snapshot: &Transaction<'_>,
    here: &Row_,
    team: &str,
    rounds: &[String],
    checked: &mut HashSet<(String, String)>,
    bound: Limit<'_>,
) -> Result<(), ReadError> {
    for round in rounds {
        if bound.is_some_and(|bound| (bound.probe)()) {
            return Err(ReadError::Cancelled);
        }
        if !checked.insert((team.to_owned(), round.clone())) {
            continue;
        }
        let foreign: Option<i64> = snapshot
            .query_row(
                "SELECT 1 FROM rounds WHERE round = ?1 AND team <> ?2 \
                 UNION ALL \
                 SELECT 1 FROM history_record_rounds AS l \
                 JOIN history_records AS r ON r.sequence = l.sequence \
                 WHERE l.round = ?1 AND r.team <> ?2 \
                 LIMIT 1",
                params![round, team],
                |row| row.get(0),
            )
            .optional()
            .map_err(query("history_record_rounds"))?;
        if foreign.is_some() {
            return Err(here.rule("round", "a record is linked to a round of another team"));
        }
    }
    Ok(())
}

/// The event in the payload of a row of `kind`.
fn event_of(here: &Row_, raw: &Raw, kind: EventKind) -> Result<HistoryEvent, ReadError> {
    let payload = here.needed("payload", raw.payload.as_deref())?;
    let event: HistoryEvent = here.value("payload", serde_json::from_str(payload))?;
    if event.kind() != kind {
        return Err(here.rule("payload", "the payload is of another kind than the row"));
    }
    if raw.key != event.key() {
        return Err(here.rule("key", "the key of the row does not match the event"));
    }
    Ok(event)
}

/// The error of a row whose key names a record its table does not have.
fn missing(here: &Row_) -> ReadError {
    here.rule("key", "the ledger names a record that its table does not have")
}

/// Checks that the ledger envelope `(at, team, rounds)` matches the underlying table record.
fn check_envelope(
    here: &Row_,
    (at, team, rounds): (Timestamp, &TeamId, &[RoundId]),
    (expected_at, expected_team, expected_rounds): (Timestamp, &TeamId, &[RoundId]),
) -> Result<(), ReadError> {
    if at != expected_at {
        return Err(here.rule("at", "the time of the row does not match its record"));
    }
    if team != expected_team {
        return Err(here.rule("team", "the team of the row does not match its record"));
    }
    if rounds != expected_rounds {
        return Err(here.rule("round", "the rounds of the row do not match its record"));
    }
    Ok(())
}

/// Returns the cached [`RunStart`] for `run`, reading it from `runs` on first sight.
fn cached_run<'a>(
    snapshot: &Transaction<'_>,
    here: &Row_,
    run: &RunId,
    caches: &'a mut Caches<'_>,
) -> Result<&'a Stored<RunStart>, ReadError> {
    if !caches.runs.contains_key(run) {
        let found = read_run_start(snapshot, run, caches.bound)?.ok_or_else(|| missing(here))?;
        caches.runs.insert(run.clone(), found);
    }
    caches.runs.get(run).ok_or_else(|| missing(here))
}

/// The record a row of the ledger of `kind` refers to, read from its own tables, with the fields cut.
fn record_of(
    snapshot: &Transaction<'_>,
    here: &Row_,
    envelope: (Timestamp, &TeamId, &[RoundId]),
    raw: &Raw,
    kind: RecordKind,
    caches: &mut Caches<'_>,
) -> Result<(Record, Cut), ReadError> {
    if caches.bound.is_some_and(|bound| (bound.probe)()) {
        return Err(ReadError::Cancelled);
    }
    let bound = caches.bound;
    let key = here.needed("key", raw.key.as_deref())?;
    let run_id = || here.value("key", RunId::from_str(key));
    match kind {
        RecordKind::Team => {
            let Stored { value, cut } =
                read_team(snapshot, &here.value("key", TeamId::from_str(key))?, bound)?.ok_or_else(|| missing(here))?;
            check_envelope(here, envelope, (value.at, &value.team, &[]))?;
            Ok((Record::Team(Box::new(value)), cut))
        }
        RecordKind::Round => {
            let Stored { value, cut } = read_round(snapshot, &here.value("key", RoundId::from_str(key))?, bound)?
                .ok_or_else(|| missing(here))?;
            check_envelope(
                here,
                envelope,
                (value.at, &value.team, std::slice::from_ref(&value.round)),
            )?;
            Ok((Record::Round(Box::new(value)), cut))
        }
        RecordKind::Run => {
            let found = cached_run(snapshot, here, &run_id()?, caches)?;
            check_envelope(here, envelope, (found.value.at, &found.value.team, &found.value.rounds))?;
            Ok((Record::Run(Box::new(found.value.clone())), found.cut.clone()))
        }
        RecordKind::Launch => {
            let run = run_id()?;
            let start = cached_run(snapshot, here, &run, caches)?;
            let Stored { value, cut } = read_launch(snapshot, &run, bound)?.ok_or_else(|| missing(here))?;
            check_envelope(here, envelope, (value.at, &start.value.team, &start.value.rounds))?;
            Ok((Record::Launch(Box::new(value)), cut))
        }
        RecordKind::RunStopCause => {
            let run = run_id()?;
            let start = cached_run(snapshot, here, &run, caches)?;
            let cause = super::read_stop_cause(snapshot, &run)?.ok_or_else(|| missing(here))?;
            let at = match read_end_at(snapshot, &run)? {
                Some(at) => at,
                None => start.value.at,
            };
            check_envelope(here, envelope, (at, &start.value.team, &start.value.rounds))?;
            Ok((Record::RunStopCause { run, cause }, Cut::default()))
        }
        RecordKind::RunEnd => {
            let run = run_id()?;
            let start = cached_run(snapshot, here, &run, caches)?;
            let Stored { value, cut } = read_end(snapshot, &run, bound)?.ok_or_else(|| missing(here))?;
            check_envelope(here, envelope, (value.at, &start.value.team, &start.value.rounds))?;
            Ok((Record::RunEnd(Box::new(value)), cut))
        }
        RecordKind::Changes => {
            let run = run_id()?;
            let start = cached_run(snapshot, here, &run, caches)?;
            let Stored { value, cut } = read_changes(snapshot, &run, bound)?.ok_or_else(|| missing(here))?;
            let at = match read_end_at(snapshot, &run)? {
                Some(at) => at,
                None => start.value.at,
            };
            check_envelope(here, envelope, (at, &start.value.team, &start.value.rounds))?;
            Ok((Record::Changes(Box::new(value)), cut))
        }
        RecordKind::Step => {
            let (run, number) = numbered(here, key)?;
            let start = cached_run(snapshot, here, &run, caches)?;
            let found = read_step(snapshot, &run, number, bound)?.ok_or_else(|| missing(here))?;
            check_envelope(here, envelope, (found.value.at, &start.value.team, &start.value.rounds))?;
            Ok((Record::Step(Box::new(found.value)), found.cut))
        }
        RecordKind::Session => {
            let (run, number) = numbered(here, key)?;
            let start = cached_run(snapshot, here, &run, caches)?;
            let value = read_session(snapshot, &run, number)?;
            check_envelope(here, envelope, (value.at, &start.value.team, &start.value.rounds))?;
            Ok((Record::Session(Box::new(value)), Cut::default()))
        }
        RecordKind::Event => Err(here.rule("kind", "an event is kept under the keyword of its kind")),
        RecordKind::Snapshot => Err(here.rule("kind", "a snapshot has a table of its own and is not in the ledger")),
        // A plan is the state of a task, kept in `plan_versions`, not in the ledger of what happened.
        RecordKind::Plan => Err(here.rule("kind", "a plan is not kept in the ledger")),
        // A judgement is kept in `step_judgements`, not in the ledger.
        RecordKind::Judgement => Err(here.rule("kind", "a judgement is not kept in the ledger")),
    }
}

/// The run and the number of a key `run/number`.
fn numbered(here: &Row_, key: &str) -> Result<(RunId, u32), ReadError> {
    let (run, number) = key
        .split_once('/')
        .ok_or_else(|| here.rule("key", "the key of a step or a session is a run and a number"))?;
    let number = here.value("key", number.parse::<u32>())?;
    Ok((here.value("key", RunId::from_str(run))?, number))
}

/// The session `number` of `run`, as it was observed.
fn read_session(snapshot: &Transaction<'_>, run: &RunId, number: u32) -> Result<RunSession, ReadError> {
    let table = "run_sessions";
    let (at, session): (String, String) = snapshot
        .query_row(
            "SELECT at, session FROM run_sessions WHERE run = ?1 AND n = ?2",
            params![run.as_str(), number],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(query(table))?;
    let here = Row_::of(table, format!("{run}/{number}"));
    let number = std::num::NonZeroU32::new(count(&here, "n", i64::from(number))?)
        .ok_or_else(|| here.rule("n", "a session number starts at one"))?;
    Ok(RunSession {
        run: run.clone(),
        number,
        at: here.value("at", parse_time(&at))?,
        session: here.value("session", SessionId::from_str(&session))?,
    })
}
