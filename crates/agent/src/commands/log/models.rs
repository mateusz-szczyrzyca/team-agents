//! Read-only model profiles and their terminal and JSON tables.
use super::{LogError, rows::CallFormat};
use agent_core::{
    local_time::Zone,
    model_profile::{ProfileRow, ReportedUsage, RunFact, profile_rows},
    state::Timestamp,
};
use agent_runtime::history::{ReadError, Reader};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Write, path::Path};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// The read budget and cancellation probe of a model-profile print.
#[derive(Clone, Copy)]
pub(crate) struct ModelRead<'a> {
    /// The most estimated history bytes to read, or `None` for an unbounded local read.
    pub(crate) limit: Option<usize>,
    /// Returns true when the caller cancelled the read.
    pub(crate) cancelled: &'a dyn Fn() -> bool,
}

/// Loads ended runs and closed rounds started in the selected local calendar days.
///
/// # Errors
/// Returns a history read, calendar range, local time or output error.
pub(crate) fn print(
    history: &Path,
    days: u32,
    now: Timestamp,
    zone: Zone,
    format: CallFormat,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let reader = Reader::open(history)?;
    print_from_reader(
        &reader,
        days,
        now,
        zone,
        format,
        out,
        ModelRead {
            limit: None,
            cancelled: &|| false,
        },
    )
}

/// Prints the model profiles read from `reader`, stopping when `read.cancelled` is true.
///
/// # Errors
/// As [`print()`], [`LogError::Cancelled`] when the read is cancelled, and [`LogError::Read`] when the facts pass
/// the read budget.
pub(crate) fn print_from_reader(
    reader: &Reader,
    days: u32,
    now: Timestamp,
    zone: Zone,
    format: CallFormat,
    out: &mut impl Write,
    read: ModelRead<'_>,
) -> Result<(), LogError> {
    let cancelled = read.cancelled;
    if cancelled() {
        return Err(LogError::Cancelled);
    }
    if days == 0 {
        return print_rows(&[], &[], days, format, out);
    }
    let today = OffsetDateTime::parse(&zone.rfc3339(now), &Rfc3339)
        .map_err(LogError::ModelsLocalTime)?
        .date();
    let first = today
        .checked_sub(time::Duration::days(i64::from(days.saturating_sub(1))))
        .ok_or(LogError::ModelsRange)?;
    let next = today.next_day().ok_or(LogError::ModelsRange)?;
    let midnight = |day| {
        zone.parse_typed(&format!("{day} 00:00:00"))
            .map_err(|source| LogError::Time { flag: "--days", source })
    };
    let from = midnight(first)?;
    let to = midnight(next)?;
    let (rounds, runs) = if let Some(limit) = read.limit {
        reader
            .model_facts_between_within(from, to, limit, cancelled)
            .map_err(map_read)?
    } else {
        let rounds = reader.round_facts_between(from, to).map_err(map_read)?;
        if cancelled() {
            return Err(LogError::Cancelled);
        }
        let runs = reader.run_facts_between(from, to).map_err(map_read)?;
        (rounds, runs)
    };
    if cancelled() {
        return Err(LogError::Cancelled);
    }
    print_rows(&profile_rows(&rounds, &runs), &runs, days, format, out)
}

/// Maps a history read failure to the log error, keeping cancellation distinct.
fn map_read(error: ReadError) -> LogError {
    match error {
        ReadError::Cancelled => LogError::Cancelled,
        error => LogError::Read(error),
    }
}

/// Prints all tables in the profile's shared ranking, or one JSON object per row.
fn print_rows(
    rows: &[ProfileRow],
    runs: &[RunFact],
    days: u32,
    format: CallFormat,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let mut reporting = BTreeMap::new();
    for run in runs.iter().filter(|run| run.calls_with_outcome > 0) {
        let count = reporting.entry((&run.agent, run.role)).or_insert(0_u64);
        *count = count.saturating_add(1);
    }
    match format {
        CallFormat::Json => {
            for row in rows {
                let reported = reporting.get(&(&row.agent, row.role)).copied().unwrap_or(0);
                writeln!(out, "{}", json_row(row, reported)).map_err(LogError::Output)?;
            }
        }
        CallFormat::Lines if rows.is_empty() => {
            writeln!(out, "No runs in the last {days} days.").map_err(LogError::Output)?;
        }
        CallFormat::Lines => {
            table(
                out,
                "Delivery",
                &[
                    "Rounds",
                    "Delivered alone",
                    "Taken — its fault",
                    "Taken — not its fault",
                    "Abandoned",
                    "Score",
                    "Approved at first review",
                    "Fix passes (avg)",
                ],
                rows,
                delivery,
            )?;
            table(
                out,
                "Time per item",
                &[
                    "To draft PR",
                    "To ready",
                    "Review to approval",
                    "To merge",
                    "Work",
                    "Runs per item",
                ],
                rows,
                times,
            )?;
            table(
                out,
                "Runs and tokens",
                &[
                    "Runs",
                    "Tokens written avg / median (coverage)",
                    "Context avg / median (coverage)",
                    "Cost per delivered item (USD)",
                    "Tool calls per run",
                    "Failed tool calls % (coverage)",
                ],
                rows,
                |row| usage(row, reporting.get(&(&row.agent, row.role)).copied().unwrap_or(0)),
            )?;
            table(
                out,
                "Problems",
                &[
                    "Its own: No status",
                    "Turn limit",
                    "Hung",
                    "Taken — its fault",
                    "Commit cuts",
                    "Failed gates per item",
                    "Checks per item",
                    "Questions per item",
                    "Human actions per item",
                    "Its provider: Rate limited",
                    "Quota exhausted",
                ],
                rows,
                problems,
            )?;
            writeln!(out, "Delivered alone means a closed round approved or merged without a handover. Score = delivered alone / (delivered alone + taken through its fault), rounded down. Times are median minutes over delivered-alone items; runs per item is a median count.").map_err(LogError::Output)?;
            writeln!(out, "A round-overdue handover after the member reported DONE (#501), a busy agent, a shift, a swap, a replacement and the provider's problems never lower the score. Handovers without its fault and abandoned rounds are excluded from the score.").map_err(LogError::Output)?;
            writeln!(out, "Some CLIs report no cost, context or tool-call outcome. Coverage shows reporting runs / runs; unknown values are —. Failed tool calls are a percentage of steps with an outcome. Per-item problem averages use delivered-alone and taken-through-its-fault rounds.").map_err(LogError::Output)?;
        }
    }
    out.flush().map_err(LogError::Output)
}

/// Pads every column to its widest visible value, leaving two spaces between columns.
fn table(
    out: &mut impl Write,
    title: &str,
    headers: &[&str],
    rows: &[ProfileRow],
    cells: impl Fn(&ProfileRow) -> Vec<String>,
) -> Result<(), LogError> {
    writeln!(out, "{title}").map_err(LogError::Output)?;
    let header = ["Model", "Role"]
        .into_iter()
        .chain(headers.iter().copied())
        .map(str::to_owned)
        .collect();
    let mut lines: Vec<Vec<String>> = vec![header];
    lines.extend(rows.iter().map(|row| {
        [row.agent.to_string(), row.role.to_string()]
            .into_iter()
            .chain(cells(row))
            .collect()
    }));
    let widths: Vec<_> = (0..headers.len().saturating_add(2))
        .map(|column| {
            lines
                .iter()
                .filter_map(|line| line.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for line in lines {
        let mut cells = line.iter().zip(&widths).peekable();
        while let Some((cell, width)) = cells.next() {
            write!(out, "{cell}").map_err(LogError::Output)?;
            if cells.peek().is_some() {
                write!(
                    out,
                    "{}",
                    " ".repeat(width.saturating_sub(cell.chars().count()).saturating_add(2))
                )
                .map_err(LogError::Output)?;
            }
        }
        writeln!(out).map_err(LogError::Output)?;
    }
    writeln!(out).map_err(LogError::Output)
}

/// Missing observations have the same marker in every table.
fn number(value: Option<impl std::fmt::Display>) -> String {
    value.map_or_else(|| "—".to_owned(), |value| value.to_string())
}
/// Averages use one decimal, except token averages which match the web table's whole numbers.
fn average(value: Option<f64>, decimals: usize) -> String {
    value.map_or_else(|| "—".to_owned(), |value| format!("{value:.decimals$}"))
}
/// Counts the closed rounds in all outcome categories.
fn round_count(row: &ProfileRow) -> Option<u64> {
    row.delivery.as_ref().map(|d| {
        d.delivered_alone
            .saturating_add(d.taken_its_fault)
            .saturating_add(d.taken_not_its_fault)
            .saturating_add(d.abandoned)
    })
}
/// Delivery metrics are absent when this row owns no closed round.
fn delivery(row: &ProfileRow) -> Vec<String> {
    match &row.delivery {
        None => vec!["—".to_owned(); 8],
        Some(d) => vec![
            number(round_count(row)),
            d.delivered_alone.to_string(),
            d.taken_its_fault.to_string(),
            d.taken_not_its_fault.to_string(),
            d.abandoned.to_string(),
            number(d.score),
            d.first_review_approved.to_string(),
            average(d.fix_passes, 1),
        ],
    }
}
/// Durations are median minutes; the final cell is a median run count.
fn times(row: &ProfileRow) -> Vec<String> {
    let t = &row.times;
    [
        t.to_draft,
        t.to_ready,
        t.review_to_approval,
        t.to_merge,
        t.work,
        t.runs_per_item,
    ]
    .map(number)
    .into()
}
/// Coverage is shown even when no run reported the metric.
fn reported(value: &ReportedUsage, runs: u64) -> String {
    format!(
        "{} / {} {}/{runs}",
        average(value.average, 0),
        number(value.median),
        value.reported
    )
}
/// Usage counts ended runs independently of the round population.
fn usage(row: &ProfileRow, reporting: u64) -> Vec<String> {
    let u = &row.usage;
    vec![
        u.runs.to_string(),
        reported(&u.tokens_written, u.runs),
        reported(&u.last_context, u.runs),
        average(u.cost_per_delivered_item, 2),
        average(u.tool_calls_per_run, 1),
        format!("{} {reporting}/{}", number(u.failed_tool_calls), u.runs),
    ]
}
/// Separates the model's problems from its provider's failures.
fn problems(row: &ProfileRow) -> Vec<String> {
    let p = &row.own;
    vec![
        p.no_status.to_string(),
        p.turn_limit.to_string(),
        p.hung.to_string(),
        p.handovers.to_string(),
        p.commit_cuts.to_string(),
        average(p.failed_gates, 1),
        average(p.checks_with_issues, 1),
        average(p.questions, 1),
        average(p.controls, 1),
        row.provider.rate_limited.to_string(),
        row.provider.quota_exhausted.to_string(),
    ]
}
/// Keeps numeric types and missing values intact for scripts.
fn json_row(row: &ProfileRow, reporting: u64) -> Value {
    let d = row.delivery.as_ref();
    let t = &row.times;
    let u = &row.usage;
    let p = &row.own;
    json!({
        "agent": row.agent, "role": row.role,
        "rounds": round_count(row), "delivered_alone": d.map(|d| d.delivered_alone),
        "taken_its_fault": d.map(|d| d.taken_its_fault), "taken_not_its_fault": d.map(|d| d.taken_not_its_fault),
        "abandoned": d.map(|d| d.abandoned), "score": d.and_then(|d| d.score),
        "first_review_approved": d.map(|d| d.first_review_approved), "fix_passes": d.and_then(|d| d.fix_passes),
        "to_draft": t.to_draft, "to_ready": t.to_ready, "review_to_approval": t.review_to_approval,
        "to_merge": t.to_merge, "work": t.work, "runs_per_item": t.runs_per_item,
        "runs": u.runs, "tokens_written": json_reported(&u.tokens_written), "last_context": json_reported(&u.last_context),
        "cost_per_delivered_item": u.cost_per_delivered_item, "tool_calls_per_run": u.tool_calls_per_run,
        "failed_tool_calls": u.failed_tool_calls, "tool_outcome_reported": reporting,
        "no_status": p.no_status, "turn_limit": p.turn_limit, "hung": p.hung, "handovers": p.handovers,
        "commit_cuts": p.commit_cuts, "failed_gates": p.failed_gates, "checks_with_issues": p.checks_with_issues,
        "questions": p.questions, "controls": p.controls,
        "rate_limited": row.provider.rate_limited, "quota_exhausted": row.provider.quota_exhausted,
    })
}
/// Each nullable token metric carries its reporting-run count.
fn json_reported(value: &ReportedUsage) -> Value {
    json!({"average": value.average, "median": value.median, "reported": value.reported})
}

#[cfg(test)]
mod tests;
