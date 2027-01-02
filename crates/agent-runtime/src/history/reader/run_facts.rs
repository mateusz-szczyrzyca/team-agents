//! Ended-run facts aggregated within one read-only history snapshot.

use agent_core::history::{EndKind, StepKind};
use agent_core::ids::RunId;
use agent_core::model_profile::RunFact;
use agent_core::state::Timestamp;
use rusqlite::{Row, Transaction, params};

use super::{Limit, ReadError, Reader, Row_, RunFactRow, STEP_RESULTS_VERSION, check_sql, count, query, take};
use crate::history::codec::{parse_time, time_key, time_key_sql};
use crate::history::migrate::version_of;
use crate::history::schema::DAEMON_LOGS_VERSION;
use crate::history::usage::{has_table, read_count};

/// Loads all related rows with one statement; materializing candidates avoids repeated table reads.
///
/// # Errors
/// [`ReadError`] when the snapshot, query or a selected value cannot be read.
pub(super) fn read(reader: &Reader, from: Timestamp, to: Timestamp) -> Result<Vec<RunFact>, ReadError> {
    read_with(reader, from, to, decode, None)
}

/// Loads the ended-run facts within `limit` bytes when given.
///
/// # Errors
/// [`ReadError`] when the snapshot, query or a selected value cannot be read, the facts pass the budget, or the read
/// is cancelled.
pub(super) fn read_within(
    reader: &Reader,
    from: Timestamp,
    to: Timestamp,
    limit: Limit<'_>,
) -> Result<Vec<RunFact>, ReadError> {
    read_with(reader, from, to, decode, limit)
}

/// Reads the same facts with the dimensions needed for historical profile filters.
pub(super) fn read_rows(reader: &Reader, from: Timestamp, to: Timestamp) -> Result<Vec<RunFactRow>, ReadError> {
    read_with(
        reader,
        from,
        to,
        |row| {
            let id: String = row.get(0).map_err(query("runs"))?;
            let here = Row_::of("runs", &id);
            let at: String = row.get(3).map_err(query("runs"))?;
            let cli: String = row.get(14).map_err(query("runs"))?;
            Ok(RunFactRow {
                run: here.value("run", id.parse())?,
                at: here.value("at", parse_time(&at))?,
                cli: here.value("cli", cli.parse())?,
                fact: decode(row)?,
            })
        },
        None,
    )
}

/// Keeps both public views on the same query without changing legacy decoding.
fn read_with<T>(
    reader: &Reader,
    from: Timestamp,
    to: Timestamp,
    decode: impl Fn(&Row<'_>) -> Result<T, ReadError>,
    limit: Limit<'_>,
) -> Result<Vec<T>, ReadError> {
    if limit.is_some_and(|bound| (bound.probe)()) {
        return Err(ReadError::Cancelled);
    }
    let tx = reader.snapshot("runs")?;
    let (_, _, usage) = usage_parts(&tx)?;
    let bytes_sql = format!(
        "SELECT COALESCE(SUM(256 + octet_length(r.run) + octet_length(r.agent) + octet_length(r.role) \
         + octet_length(r.at) + octet_length(r.task) + octet_length(r.cli) + octet_length(e.at) \
         + octet_length(e.how)), 0) FROM runs r JOIN run_ends e ON e.run = r.run {usage} \
         WHERE ({}) >= ?1 AND ({}) < ?2",
        time_key_sql!("r.at"),
        time_key_sql!("r.at"),
    );
    check_sql(&tx, "runs", &bytes_sql, params![time_key(from), time_key(to)], limit)?;
    let sql = statement(&tx)?;
    let mut statement = tx.prepare(&sql).map_err(query("runs"))?;
    let mut rows = statement
        .query(params![time_key(from), time_key(to)])
        .map_err(query("runs"))?;
    let mut facts = Vec::new();
    while let Some(row) = rows.next().map_err(query("runs"))? {
        if limit.is_some() {
            let id: String = row.get(0).map_err(query("runs"))?;
            let agent: String = row.get(1).map_err(query("runs"))?;
            let role: String = row.get(2).map_err(query("runs"))?;
            let at: String = row.get(3).map_err(query("runs"))?;
            let ended: String = row.get(4).map_err(query("runs"))?;
            let how: String = row.get(5).map_err(query("runs"))?;
            let cli: String = row.get(14).map_err(query("runs"))?;
            take(
                limit,
                256 + id.len() + agent.len() + role.len() + at.len() + ended.len() + how.len() + cli.len(),
            )?;
        }
        facts.push(decode(row)?);
    }
    Ok(facts)
}

/// The usage columns and join of the current schema.
fn usage_parts(tx: &Transaction<'_>) -> Result<(&'static str, &'static str, &'static str), ReadError> {
    if has_table(tx)? {
        Ok((
            "u.tokens_written",
            "u.last_context",
            "LEFT JOIN run_usage u ON u.run = r.run",
        ))
    } else {
        Ok(("NULL", "NULL", ""))
    }
}

/// The same statement supports historical schemas without usage, results or daemon logs.
fn statement(tx: &Transaction<'_>) -> Result<String, ReadError> {
    let version = version_of(tx).map_err(query("runs"))?;
    let (tokens, context, usage) = usage_parts(tx)?;
    let outcome = if version >= STEP_RESULTS_VERSION {
        "s.outcome"
    } else {
        "NULL"
    };
    let cuts = if version >= DAEMON_LOGS_VERSION {
        format!(
            "SELECT r.run, COUNT(*) AS commit_cuts FROM daemon_logs d JOIN selected r \
             ON d.task = r.task AND ({}) >= ({}) AND ({}) <= ({}) \
             WHERE d.event = 'commit_cut' GROUP BY r.run",
            time_key_sql!("d.at"),
            time_key_sql!("r.at"),
            time_key_sql!("d.at"),
            time_key_sql!("r.ended"),
        )
    } else {
        "SELECT NULL AS run, 0 AS commit_cuts WHERE 0".to_owned()
    };
    // Aggregate each one-to-many relation separately so steps cannot multiply commit cuts.
    Ok(format!(
        "WITH selected AS MATERIALIZED (\
           SELECT r.run, r.agent, r.role, r.at, r.task, r.cli, e.at AS ended, e.how, \
                  {tokens} AS tokens_written, {context} AS last_context \
           FROM runs r JOIN run_ends e ON e.run = r.run {usage} \
           WHERE ({}) >= ?1 AND ({}) < ?2\
         ), calls AS (\
           SELECT s.run, \
             SUM(CASE WHEN s.kind IN ('command','file_edit','bus_call','tool_call') THEN 1 ELSE 0 END) AS tool_calls, \
             COUNT({outcome}) AS calls_with_outcome, \
             SUM(CASE WHEN {outcome} = 'failed' THEN 1 ELSE 0 END) AS failed_calls, \
             MIN(CASE WHEN s.kind NOT IN \
               ('message','command','file_edit','bus_call','tool_call','error','info','control','result') \
               THEN s.kind END) AS bad_kind, \
             MIN(CASE WHEN {outcome} NOT IN ('ok','failed') THEN {outcome} END) AS bad_outcome \
           FROM steps s JOIN selected r ON r.run = s.run GROUP BY s.run\
         ), cuts AS ({cuts}) \
         SELECT r.run, r.agent, r.role, r.at, r.ended, r.how, r.tokens_written, r.last_context, \
                COALESCE(c.tool_calls,0), COALESCE(c.calls_with_outcome,0), COALESCE(c.failed_calls,0), \
                c.bad_kind, c.bad_outcome, COALESCE(cuts.commit_cuts,0), r.cli \
         FROM selected r LEFT JOIN calls c ON c.run = r.run LEFT JOIN cuts ON cuts.run = r.run \
         ORDER BY {}, r.run",
        time_key_sql!("r.at"),
        time_key_sql!("r.at"),
        time_key_sql!("r.at"),
    ))
}

/// Decodes the aggregate without converting absent usage into a reported zero.
fn decode(row: &Row<'_>) -> Result<RunFact, ReadError> {
    let id: String = row.get(0).map_err(query("runs"))?;
    let run_row = Row_::of("runs", &id);
    let run: RunId = run_row.value("run", id.parse())?;
    let text = |n| row.get::<_, String>(n).map_err(query("runs"));
    let started = run_row.value("at", parse_time(&text(3)?))?;
    let end_row = Row_::of("run_ends", &id);
    let ended = end_row.value("at", parse_time(&text(4)?))?;
    if ended < started {
        return Err(end_row.rule("at", "a run ends at or after its start"));
    }
    let how: EndKind = end_row.value("how", text(5)?.parse())?;
    validate_steps(row, &id)?;
    let steps = Row_::of("steps", &id);
    let cuts = Row_::of("daemon_logs", &id);
    Ok(RunFact {
        agent: run_row.value("agent", text(1)?.parse())?,
        role: run_row.value("role", text(2)?.parse())?,
        how,
        tokens_written: read_count(&run, row.get(6).map_err(query("run_usage"))?)?,
        last_context: read_count(&run, row.get(7).map_err(query("run_usage"))?)?,
        tool_calls: count(&steps, "tool_calls", row.get(8).map_err(query("steps"))?)?,
        calls_with_outcome: count(&steps, "calls_with_outcome", row.get(9).map_err(query("steps"))?)?,
        failed_calls: count(&steps, "failed_calls", row.get(10).map_err(query("steps"))?)?,
        commit_cuts: count(&cuts, "commit_cuts", row.get(13).map_err(query("daemon_logs"))?)?,
    })
}

/// Aggregation must not hide an unknown stored step kind or outcome.
fn validate_steps(row: &Row<'_>, run: &str) -> Result<(), ReadError> {
    let here = Row_::of("steps", run);
    let bad_kind: Option<String> = row.get(11).map_err(query("steps"))?;
    if let Some(kind) = bad_kind {
        here.value("kind", kind.parse::<StepKind>())?;
    }
    let bad_outcome: Option<String> = row.get(12).map_err(query("steps"))?;
    if bad_outcome.is_some() {
        return Err(here.rule("outcome", "an outcome is ok or failed"));
    }
    Ok(())
}
