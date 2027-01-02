//! Closed-round facts assembled from a single read-only history snapshot.

use std::collections::BTreeMap;

use agent_core::history::{EventKind, HistoryEvent};
use agent_core::ids::{AgentName, RoundId, TaskId};
use agent_core::kinds::{CliKind, Role};
use agent_core::log::LogEvent;
use agent_core::model_profile::{HandoverFact, HandoverReason, RoundFacts, RunSpan};
use agent_core::protocol::Target;
use agent_core::state::{GateOutcome, Timestamp};
use agent_core::status::RunOutcome;
use rusqlite::{Transaction, params};
use serde::Deserialize;

use super::{Limit, ReadError, Reader, Row_, check_sql, query, take};
use crate::history::codec::{parse_time, time_key, time_key_sql};
use crate::history::migrate::version_of;
use crate::history::schema::DAEMON_LOGS_VERSION;
use crate::history::usage::has_table;

/// The half-open opening-time predicate, normalised for older timestamp precision.
const WINDOW: &str = concat!(time_key_sql!("r.at"), " >= ?1 AND ", time_key_sql!("r.at"), " < ?2");

/// A linked run, including the task needed to attribute handovers and task events.
#[derive(Debug)]
struct OwnerRun {
    /// Model that ran it.
    agent: AgentName,
    /// Task held during the run.
    task: TaskId,
    /// Role at launch.
    role: Role,
    /// CLI at launch.
    cli: CliKind,
    /// Work interval, possibly unfinished.
    span: RunSpan,
    /// Whether the run reported completion.
    done: bool,
    /// Reported cost, absent when coverage is incomplete.
    cost: Option<f64>,
}

/// A round and its chronological runs and decoded events.
#[derive(Debug)]
struct Round {
    /// Opening time used for range membership.
    opened: Timestamp,
    /// Runs ordered by start time.
    runs: Vec<OwnerRun>,
    /// Valid daemon events ordered by occurrence.
    events: Vec<(Timestamp, HistoryEvent)>,
    /// Matching task log entries, ordered by occurrence.
    handovers: Vec<(Timestamp, TaskId, Handover)>,
}

/// The shape of a handover log's fields; an absent reason is a replacement.
#[derive(Debug, Deserialize)]
struct Handover {
    /// Holder before the handover.
    from: AgentName,
    /// Recorded explanation, including words introduced by later daemons.
    reason: Option<String>,
}

/// Only the closure's end is open text, so an unknown end remains a read error.
#[derive(Debug, Deserialize)]
struct Closure {
    /// Required event discriminant of the daemon payload.
    event: String,
    /// The round named by the closure.
    round: RoundId,
    /// The persisted end keyword.
    end: String,
}

/// Reads the related tables once each while the same transaction holds the snapshot.
pub(super) fn read(reader: &Reader, from: Timestamp, to: Timestamp) -> Result<Vec<RoundFacts>, ReadError> {
    read_within(reader, from, to, None)
}

/// Reads the related tables once each within `limit` bytes when given, while the same transaction holds the
/// snapshot.
pub(super) fn read_within(
    reader: &Reader,
    from: Timestamp,
    to: Timestamp,
    limit: Limit<'_>,
) -> Result<Vec<RoundFacts>, ReadError> {
    if limit.is_some_and(|bound| (bound.probe)()) {
        return Err(ReadError::Cancelled);
    }
    let tx = reader.snapshot("rounds")?;
    let bounds = [time_key(from), time_key(to)];
    let mut rounds = openings(&tx, &bounds, limit)?;
    runs(&tx, &bounds, &mut rounds, limit)?;
    events(&tx, &bounds, &mut rounds, limit)?;
    handovers(&tx, &bounds, &mut rounds, limit)?;
    let mut facts = rounds
        .into_iter()
        .filter_map(|(id, round)| finish(id, &round))
        .collect::<Vec<_>>();
    facts.sort_by(|a, b| a.opened.cmp(&b.opened).then_with(|| a.round.cmp(&b.round)));
    Ok(facts)
}

/// Loads candidate openings without requiring a closure or an owner yet.
fn openings(
    tx: &Transaction<'_>,
    bounds: &[String; 2],
    limit: Limit<'_>,
) -> Result<BTreeMap<RoundId, Round>, ReadError> {
    let sql = format!("SELECT r.round, r.at FROM rounds r WHERE {WINDOW}");
    let bytes_sql = format!(
        "SELECT COALESCE(SUM(128 + octet_length(r.round) + octet_length(r.at)), 0) \
         FROM rounds r WHERE {WINDOW}"
    );
    check_sql(tx, "rounds", &bytes_sql, params![bounds[0], bounds[1]], limit)?;
    let mut statement = tx.prepare(&sql).map_err(query("rounds"))?;
    let mut rows = statement
        .query(params![bounds[0], bounds[1]])
        .map_err(query("rounds"))?;
    let mut rounds = BTreeMap::new();
    while let Some(row) = rows.next().map_err(query("rounds"))? {
        let id: String = row.get(0).map_err(query("rounds"))?;
        let at: String = row.get(1).map_err(query("rounds"))?;
        take(limit, 128 + id.len() + at.len())?;
        let here = Row_::of("rounds", &id);
        rounds.insert(
            here.value("round", id.parse())?,
            Round {
                opened: here.value("at", parse_time(&at))?,
                runs: Vec::new(),
                events: Vec::new(),
                handovers: Vec::new(),
            },
        );
    }
    Ok(rounds)
}

/// Loads runs and optional usage in start order, retaining unfinished spans.
fn runs(
    tx: &Transaction<'_>,
    bounds: &[String; 2],
    rounds: &mut BTreeMap<RoundId, Round>,
    limit: Limit<'_>,
) -> Result<(), ReadError> {
    let (cost, join) = if has_table(tx)? {
        ("u.cost_usd", "LEFT JOIN run_usage u ON u.run = s.run")
    } else {
        ("NULL", "")
    };
    let sql = format!(
        "SELECT r.round, s.run, s.task, s.agent, s.role, s.cli, s.at, e.at, e.outcome, {cost} \
        FROM rounds r JOIN run_rounds rr ON rr.round = r.round JOIN runs s ON s.run = rr.run \
        LEFT JOIN run_ends e ON e.run = s.run {join} WHERE {WINDOW} ORDER BY {}, s.run",
        time_key_sql!("s.at")
    );
    let bytes_sql = format!(
        "SELECT COALESCE(SUM(256 + octet_length(r.round) + octet_length(s.run) + octet_length(s.task) \
         + octet_length(s.agent) + octet_length(s.role) + octet_length(s.cli) + octet_length(s.at) \
         + COALESCE(octet_length(e.at), 0) + COALESCE(octet_length(e.outcome), 0)), 0) \
         FROM rounds r JOIN run_rounds rr ON rr.round = r.round JOIN runs s ON s.run = rr.run \
         LEFT JOIN run_ends e ON e.run = s.run {join} WHERE {WINDOW}"
    );
    check_sql(tx, "runs", &bytes_sql, params![bounds[0], bounds[1]], limit)?;
    let mut statement = tx.prepare(&sql).map_err(query("runs"))?;
    let mut rows = statement.query(params![bounds[0], bounds[1]]).map_err(query("runs"))?;
    while let Some(row) = rows.next().map_err(query("runs"))? {
        let round_raw: String = row.get(0).map_err(query("runs"))?;
        let id: String = row.get(1).map_err(query("runs"))?;
        let text = |n| row.get::<_, String>(n).map_err(query("runs"));
        let task_raw = text(2)?;
        let agent_raw = text(3)?;
        let role_raw = text(4)?;
        let cli_raw = text(5)?;
        let start_raw = text(6)?;
        let ended: Option<String> = row.get(7).map_err(query("runs"))?;
        let outcome: Option<String> = row.get(8).map_err(query("runs"))?;
        take(
            limit,
            256 + round_raw.len()
                + id.len()
                + task_raw.len()
                + agent_raw.len()
                + role_raw.len()
                + cli_raw.len()
                + start_raw.len()
                + ended.as_ref().map_or(0, String::len)
                + outcome.as_ref().map_or(0, String::len),
        )?;
        let here = Row_::of("runs", id);
        let round = here.value("round", round_raw.parse::<RoundId>())?;
        let run = OwnerRun {
            agent: here.value("agent", agent_raw.parse())?,
            task: here.value("task", task_raw.parse())?,
            role: here.value("role", role_raw.parse())?,
            cli: here.value("cli", cli_raw.parse())?,
            span: RunSpan {
                started: here.value("at", parse_time(&start_raw))?,
                ended: ended.map(|at| here.value("at", parse_time(&at))).transpose()?,
            },
            done: outcome
                .map(|value| here.value("outcome", value.parse::<RunOutcome>()))
                .transpose()?
                == Some(RunOutcome::Done),
            cost: row.get(9).map_err(query("runs"))?,
        };
        if let Some(round) = rounds.get_mut(&round) {
            round.runs.push(run);
        }
    }
    Ok(())
}

/// Reads linked event payloads, omitting malformed daemon output as the profile contract requires.
fn events(
    tx: &Transaction<'_>,
    bounds: &[String; 2],
    rounds: &mut BTreeMap<RoundId, Round>,
    limit: Limit<'_>,
) -> Result<(), ReadError> {
    let sql = format!(
        "SELECT r.round, h.sequence, h.at, h.kind, h.payload FROM rounds r \
        JOIN history_record_rounds hr ON hr.round = r.round JOIN history_records h ON h.sequence = hr.sequence \
        WHERE {WINDOW} AND h.payload IS NOT NULL ORDER BY {}, h.sequence",
        time_key_sql!("h.at")
    );
    let bytes_sql = format!(
        "SELECT COALESCE(SUM(128 + octet_length(r.round) + octet_length(h.kind) + octet_length(h.at) \
         + octet_length(h.payload)), 0) FROM rounds r JOIN history_record_rounds hr ON hr.round = r.round \
         JOIN history_records h ON h.sequence = hr.sequence WHERE {WINDOW} AND h.payload IS NOT NULL"
    );
    check_sql(tx, "history_records", &bytes_sql, params![bounds[0], bounds[1]], limit)?;
    let mut statement = tx.prepare(&sql).map_err(query("history_records"))?;
    let mut rows = statement
        .query(params![bounds[0], bounds[1]])
        .map_err(query("history_records"))?;
    while let Some(row) = rows.next().map_err(query("history_records"))? {
        let sequence: i64 = row.get(1).map_err(query("history_records"))?;
        let id_raw: String = row.get(0).map_err(query("history_records"))?;
        let at_raw: String = row.get(2).map_err(query("history_records"))?;
        let kind: String = row.get(3).map_err(query("history_records"))?;
        let payload: String = row.get(4).map_err(query("history_records"))?;
        take(limit, 128 + id_raw.len() + kind.len() + at_raw.len() + payload.len())?;
        let here = Row_::of("history_records", sequence.to_string());
        let id = here.value("round", id_raw.parse::<RoundId>())?;
        if kind == EventKind::RoundClosed.to_string() {
            // Unknown end keywords are incompatible data; other malformed payloads merely omit a fact.
            if let Ok(closure) = serde_json::from_str::<Closure>(&payload)
                && closure.event == EventKind::RoundClosed.to_string()
            {
                let end = here.value("payload", closure.end.parse())?;
                if closure.round == id
                    && let Some(round) = rounds.get_mut(&id)
                {
                    round.events.push((
                        here.value("at", parse_time(&at_raw))?,
                        HistoryEvent::RoundClosed { round: id, end },
                    ));
                }
            }
            continue;
        }
        // Profiles deliberately tolerate unreadable daemon payloads without producing diagnostics.
        let Ok(event) = serde_json::from_str::<HistoryEvent>(&payload) else {
            continue;
        };
        if let Some(round) = rounds.get_mut(&id) {
            round.events.push((here.value("at", parse_time(&at_raw))?, event));
        }
    }
    Ok(())
}

/// Reads task handovers in batches, restricting attribution to linked tasks and later to the owner.
fn handovers(
    tx: &Transaction<'_>,
    bounds: &[String; 2],
    rounds: &mut BTreeMap<RoundId, Round>,
    limit: Limit<'_>,
) -> Result<(), ReadError> {
    if version_of(tx).map_err(query("daemon_logs"))? < DAEMON_LOGS_VERSION {
        return Ok(());
    }
    let sql = format!(
        "SELECT r.round, l.id, l.at, l.task, l.fields FROM rounds r JOIN daemon_logs l \
        ON EXISTS (SELECT 1 FROM run_rounds rr JOIN runs s ON s.run = rr.run WHERE rr.round = r.round AND s.task = l.task) \
        WHERE {WINDOW} AND l.event = ?3 ORDER BY {}, l.id",
        time_key_sql!("l.at")
    );
    let bytes_sql = format!(
        "SELECT COALESCE(SUM(128 + octet_length(r.round) + octet_length(l.at) + octet_length(l.task) \
         + octet_length(l.fields)), 0) FROM rounds r JOIN daemon_logs l \
         ON EXISTS (SELECT 1 FROM run_rounds rr JOIN runs s ON s.run = rr.run WHERE rr.round = r.round AND s.task = l.task) \
         WHERE {WINDOW} AND l.event = ?3"
    );
    let arguments = params![bounds[0], bounds[1], LogEvent::TaskHandedOver.as_str()];
    check_sql(tx, "daemon_logs", &bytes_sql, arguments, limit)?;
    let mut statement = tx.prepare(&sql).map_err(query("daemon_logs"))?;
    let mut rows = statement
        .query(params![bounds[0], bounds[1], LogEvent::TaskHandedOver.as_str()])
        .map_err(query("daemon_logs"))?;
    while let Some(row) = rows.next().map_err(query("daemon_logs"))? {
        let id_raw: String = row.get(0).map_err(query("daemon_logs"))?;
        let key: i64 = row.get(1).map_err(query("daemon_logs"))?;
        let at_raw: String = row.get(2).map_err(query("daemon_logs"))?;
        let task_raw: String = row.get(3).map_err(query("daemon_logs"))?;
        let fields_raw: String = row.get(4).map_err(query("daemon_logs"))?;
        take(
            limit,
            128 + id_raw.len() + at_raw.len() + task_raw.len() + fields_raw.len(),
        )?;
        // Log fields are daemon output too: an unreadable handover is omitted, without a warning.
        let Ok(fields) = serde_json::from_str::<Handover>(&fields_raw) else {
            continue;
        };
        let here = Row_::of("daemon_logs", key.to_string());
        let id = here.value("round", id_raw.parse::<RoundId>())?;
        if let Some(round) = rounds.get_mut(&id) {
            round.handovers.push((
                here.value("at", parse_time(&at_raw))?,
                here.value("task", task_raw.parse())?,
                fields,
            ));
        }
    }
    Ok(())
}

/// Chooses the eligible owner before projecting its work, task events and handovers.
fn finish(id: RoundId, round: &Round) -> Option<RoundFacts> {
    let owner = round
        .runs
        .iter()
        .find(|r| matches!(r.role, Role::Member | Role::Worker | Role::Solo))
        .or_else(|| round.runs.iter().find(|r| r.role == Role::Coordinator))?;
    let (closed, end) = round.events.iter().find_map(|(at, event)| {
        if let HistoryEvent::RoundClosed { end, .. } = event {
            Some((*at, *end))
        } else {
            None
        }
    })?;
    let owner_runs = round
        .runs
        .iter()
        .filter(|r| r.agent == owner.agent)
        .map(|r| r.span)
        .collect();
    let cost_usd = round
        .runs
        .iter()
        .filter(|r| r.agent == owner.agent)
        .map(|r| r.cost)
        .sum();
    let done_at = round
        .runs
        .iter()
        .filter(|run| run.task == owner.task && run.done)
        .filter_map(|run| run.span.ended)
        .min();
    let handovers = round
        .handovers
        .iter()
        .filter(|(at, task, fields)| {
            *task == owner.task && fields.from == owner.agent && *at >= round.opened && *at <= closed
        })
        .map(|(at, _, fields)| HandoverFact {
            reason: HandoverReason::parse(fields.reason.as_deref()),
            owner_done_before: done_at.is_some_and(|end| end < *at),
        })
        .collect();
    let mut facts = RoundFacts {
        round: id,
        owner: owner.agent.clone(),
        role: owner.role,
        cli: owner.cli,
        end,
        opened: round.opened,
        closed,
        draft_at: None,
        ready_at: None,
        review_asked_at: None,
        approved_at: None,
        fix_passes: 0,
        handovers,
        owner_runs,
        gates_failed_before_pass: 0,
        checks_with_issues: 0,
        questions: 0,
        controls: 0,
        cost_usd,
    };
    task_events(&mut facts, &owner.task, &round.events);
    Some(facts)
}

/// Accumulates chronological task problems and first PR milestones; review chooses the lowest pass.
fn task_events(facts: &mut RoundFacts, task: &TaskId, events: &[(Timestamp, HistoryEvent)]) {
    let mut review_pass = None;
    let mut passed_gate = false;
    for (at, event) in events {
        if let HistoryEvent::PullOpened { .. } = event {
            facts.draft_at.get_or_insert(*at);
        }
        if let HistoryEvent::PullReady { .. } = event {
            facts.ready_at.get_or_insert(*at);
        }
        if let HistoryEvent::PullApproved { .. } = event {
            facts.approved_at.get_or_insert(*at);
        }
        if let HistoryEvent::ReviewAsked { pass, .. } = event
            && review_pass.is_none_or(|old| *pass < old)
        {
            review_pass = Some(*pass);
            facts.review_asked_at = Some(*at);
        }
        if let HistoryEvent::FixPassStarted { .. } = event {
            facts.fix_passes = facts.fix_passes.saturating_add(1);
        }
        if let HistoryEvent::Checked { issues, .. } = event
            && !issues.is_empty()
        {
            facts.checks_with_issues = facts.checks_with_issues.saturating_add(1);
        }
        if let HistoryEvent::QuestionAsked { task: target, .. } = event
            && target == task
        {
            facts.questions = facts.questions.saturating_add(1);
        }
        if let HistoryEvent::Controlled {
            target: Target::Task(target),
            ..
        } = event
            && target == task
        {
            facts.controls = facts.controls.saturating_add(1);
        }
        if let HistoryEvent::Gate {
            task: target, record, ..
        } = event
            && target == task
            && !passed_gate
        {
            match record.result.outcome {
                GateOutcome::Passed => passed_gate = true,
                GateOutcome::Failed { .. } | GateOutcome::TimedOut | GateOutcome::TestCensusMismatch { .. } => {
                    facts.gates_failed_before_pass = facts.gates_failed_before_pass.saturating_add(1);
                }
            }
        }
    }
}
