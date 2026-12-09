//! Model profiles from independently filtered closed rounds and ended runs.
use super::{Cached, ClosedDays, Error, Grouped, admits, filter::Filters, local};
use crate::html::{Html, Markup};
use agent_core::{
    local_time::Zone,
    model_profile::{ProfileRow, ReportedUsage, RoundFacts, profile_rows},
    state::Timestamp,
};
use agent_runtime::history::{ReadError, Reader, RunFactRow};
use std::{collections::BTreeMap, sync::Arc};

/// One historical fact grouped by its opening or start day and original dimensions.
#[derive(Debug, Clone)]
pub(super) enum Fact {
    /// A closed item attributed to its original owner.
    Round(RoundFacts),
    /// An ended run, including its historical CLI.
    Run(RunFactRow),
}
/// Immutable facts grouped by local start day, role and CLI.
pub(super) type Days = Grouped<Vec<Fact>>;
/// Profile snapshots share the page's refresh interval.
#[derive(Debug, Default)]
pub(super) struct Cache {
    /// All closed rounds and ended runs, including past days that can gain completions.
    days: Arc<Days>,
    /// Time of the last successful refresh, supplied by the page's clock.
    refreshed: Option<Timestamp>,
}
impl Cache {
    /// Reloads facts, including late completions on past start days.
    pub(super) fn refresh_with(
        &mut self,
        now: Timestamp,
        zone: Zone,
        load: impl FnOnce(Timestamp, Timestamp) -> Result<Vec<Fact>, ReadError>,
    ) -> Result<Arc<Days>, Error> {
        Cached {
            days: &mut self.days,
            refreshed: &mut self.refreshed,
        }
        .refresh(
            now,
            zone,
            ClosedDays::Reread,
            load,
            |fact| match fact {
                Fact::Round(r) => (r.opened, r.role, r.cli),
                Fact::Run(r) => (r.at, r.fact.role, r.cli),
            },
            Vec::push,
        )
    }
}
/// Loads both profile populations using their independent start-time ranges.
pub(super) fn read(reader: &Reader, from: Timestamp, to: Timestamp) -> Result<Vec<Fact>, ReadError> {
    let rounds = reader.round_facts_between(from, to)?;
    let runs = reader.run_fact_rows_between(from, to)?;
    Ok(rounds
        .into_iter()
        .map(Fact::Round)
        .chain(runs.into_iter().map(Fact::Run))
        .collect())
}
/// Renders the four identically ordered tables after applying all page filters.
pub(super) fn render(days: &Days, now: Timestamp, zone: Zone, filters: &Filters) -> Result<Markup, Error> {
    let (rounds, runs) = selected(days, now, zone, filters)?;
    let rows = profile_rows(&rounds, &runs);
    let mut h = Html::new();
    h.raw("<section id=\"stats-models\"><h2>Models</h2>");
    if rows.is_empty() {
        h.raw("<p>No runs in this range.</p></section>");
        return Ok(h.finish());
    }
    table(
        &mut h,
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
        &rows,
        delivery,
    );
    table(
        &mut h,
        "Time per item",
        &[
            "To draft PR",
            "To ready",
            "Review to approval",
            "To merge",
            "Work",
            "Runs per item",
        ],
        &rows,
        |h, r| {
            for n in [
                r.times.to_draft,
                r.times.to_ready,
                r.times.review_to_approval,
                r.times.to_merge,
                r.times.work,
                r.times.runs_per_item,
            ] {
                cell(h, &number(n));
            }
        },
    );
    usage_table(&mut h, &rows, &runs);
    table(
        &mut h,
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
        &rows,
        |h, r| {
            for n in [
                r.own.no_status,
                r.own.turn_limit,
                r.own.hung,
                r.own.handovers,
                r.own.commit_cuts,
            ] {
                cell(h, &n.to_string());
            }
            for n in [
                r.own.failed_gates,
                r.own.checks_with_issues,
                r.own.questions,
                r.own.controls,
            ] {
                cell(h, &decimal(n, 1));
            }
            for n in [r.provider.rate_limited, r.provider.quota_exhausted] {
                cell(h, &n.to_string());
            }
        },
    );
    h.raw("<p>Delivered alone means a closed round approved or merged without a handover. Score = delivered alone / (delivered alone + taken through its fault), rounded down; the bar shows that percentage. Times are median minutes over delivered-alone items; runs per item is a median count.</p>")
        .raw("<p>A round-overdue handover after the member reported DONE (#501), a busy agent, a shift, a swap, a replacement and the provider's problems never lower the score. Handovers without its fault and abandoned rounds are excluded from the score.</p>")
        .raw("<p>Some CLIs report no cost, context or tool-call outcome. Coverage shows reporting runs / runs; unknown values are —. Failed tool calls are a percentage of steps with an outcome. Per-item problem averages use delivered-alone and taken-through-its-fault rounds.</p></section>");
    Ok(h.finish())
}
/// Selects opening/start days and dimensions before computing medians over the whole range.
fn selected(
    days: &Days,
    now: Timestamp,
    zone: Zone,
    filters: &Filters,
) -> Result<(Vec<RoundFacts>, Vec<agent_core::model_profile::RunFact>), Error> {
    let today = local(now, zone)?.date();
    let first = filters
        .days
        .map(|n| {
            today
                .checked_sub(time::Duration::days(i64::from(n.saturating_sub(1))))
                .ok_or(Error::Range)
        })
        .transpose()?;
    let mut rounds = Vec::new();
    let mut runs = Vec::new();
    for (day, groups) in days {
        if *day > today || first.is_some_and(|first| *day < first) {
            continue;
        }
        for ((role, cli), facts) in groups {
            if !admits(filters, *role, *cli) {
                continue;
            }
            for fact in facts {
                match fact {
                    Fact::Round(r) => rounds.push(r.clone()),
                    Fact::Run(r) => runs.push(r.fact.clone()),
                }
            }
        }
    }
    Ok((rounds, runs))
}
/// Counts outcome-reporting runs once, without scanning the population for every model.
fn usage_table(h: &mut Html, rows: &[ProfileRow], runs: &[agent_core::model_profile::RunFact]) {
    let mut reported = BTreeMap::new();
    for run in runs.iter().filter(|run| run.calls_with_outcome > 0) {
        let count = reported.entry((&run.agent, run.role)).or_insert(0_u64);
        *count = count.saturating_add(1);
    }
    table(
        h,
        "Runs and tokens",
        &[
            "Runs",
            "Tokens written avg / median",
            "Context avg / median",
            "Cost per delivered item (USD)",
            "Tool calls per run",
            "Failed tool calls %",
        ],
        rows,
        |h, r| {
            cell(h, &r.usage.runs.to_string());
            for usage in [&r.usage.tokens_written, &r.usage.last_context] {
                usage_cell(h, usage, r.usage.runs);
            }
            cell(h, &decimal(r.usage.cost_per_delivered_item, 2));
            cell(h, &decimal(r.usage.tool_calls_per_run, 1));
            let outcomes = reported.get(&(&r.agent, r.role)).map_or(0, |count| *count);
            h.raw("<td>").text(&number(r.usage.failed_tool_calls)).raw(" ");
            coverage(h, outcomes, r.usage.runs);
            h.raw("</td>");
        },
    );
}
/// One scrollable table with the same model/role columns and ordering as every other table.
fn table(h: &mut Html, caption: &str, headers: &[&str], rows: &[ProfileRow], cells: impl Fn(&mut Html, &ProfileRow)) {
    h.raw("<div class=\"stats-table\"><table class=\"profile-table\"><caption>")
        .text(caption)
        .raw("</caption><thead><tr><th scope=\"col\">Model</th><th scope=\"col\">Role</th>");
    for header in headers {
        h.raw("<th scope=\"col\">").text(header).raw("</th>");
    }
    h.raw("</tr></thead><tbody>");
    for row in rows {
        h.raw("<tr><th scope=\"row\">").text(row.agent.as_str()).raw("</th>");
        cell(h, &row.role.to_string());
        cells(h, row);
        h.raw("</tr>");
    }
    h.raw("</tbody></table></div>");
}
/// Delivery values stay unknown as a group when no closed round belongs to the row.
fn delivery(h: &mut Html, row: &ProfileRow) {
    let Some(d) = &row.delivery else {
        for _ in 0..5 {
            cell(h, "—");
        }
        score(h, None);
        cell(h, "—");
        cell(h, "—");
        return;
    };
    let rounds = d
        .delivered_alone
        .saturating_add(d.taken_its_fault)
        .saturating_add(d.taken_not_its_fault)
        .saturating_add(d.abandoned);
    for n in [
        rounds,
        d.delivered_alone,
        d.taken_its_fault,
        d.taken_not_its_fault,
        d.abandoned,
    ] {
        cell(h, &n.to_string());
    }
    score(h, d.score);
    cell(h, &d.first_review_approved.to_string());
    cell(h, &decimal(d.fix_passes, 1));
}
/// A percentage bar is present only for a defined delivery score.
fn score(h: &mut Html, value: Option<u8>) {
    h.raw("<td class=\"profile-score\">");
    if let Some(score) = value {
        h.raw("<span class=\"profile-bar\" style=\"")
            .attr(&format!("width: {score}%"))
            .raw("\"></span>");
    }
    h.raw("<span class=\"profile-value\">")
        .text(&number(value))
        .raw("</span></td>");
}
/// A reported mean/median pair always states its population, including zero coverage.
fn usage_cell(h: &mut Html, usage: &ReportedUsage, runs: u64) {
    h.raw("<td>")
        .text(&format!("{} / {}", decimal(usage.average, 0), number(usage.median)))
        .raw(" ");
    coverage(h, usage.reported, runs);
    h.raw("</td>");
}
/// Coverage is a run count, distinct from an outcome's step denominator.
fn coverage(h: &mut Html, reported: u64, runs: u64) {
    h.raw("<small class=\"profile-cover\">")
        .text(&format!("{reported}/{runs}"))
        .raw("</small>");
}
/// Plain escaped numeric cell, aligned by CSS.
fn cell(h: &mut Html, value: &str) {
    h.raw("<td>").text(value).raw("</td>");
}
/// Missing facts stay distinct from reported zeroes.
fn number(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "—".to_owned(), |v| v.to_string())
}
/// Precision follows the units of the displayed measure.
fn decimal(value: Option<f64>, precision: usize) -> String {
    value.map_or_else(|| "—".to_owned(), |v| format!("{v:.precision$}"))
}
#[cfg(test)]
mod tests;
