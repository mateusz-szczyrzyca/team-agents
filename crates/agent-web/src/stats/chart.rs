//! Accessible SVG line charts and their equivalent daily tables.
use super::{Error, ROLES};
use crate::html::{Html, Markup};
use agent_core::kinds::Role;
use agent_core::prompt_stats::{DayStats, estimated_tokens};
use std::collections::BTreeMap;
use time::Date;

/// The unit of one chart; characters and tokens never share an axis.
#[derive(Clone, Copy, Debug)]
pub(super) enum Measure {
    /// Unicode scalar values in the prompt.
    Characters,
    /// Approximate model tokens.
    Tokens,
}
impl Measure {
    /// Applies the core's token estimate where requested.
    fn value(self, chars: u64) -> u64 {
        match self {
            Self::Characters => chars,
            Self::Tokens => estimated_tokens(chars),
        }
    }
    /// Stable DOM id and displayed unit.
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Characters => ("stats-characters", "characters"),
            Self::Tokens => ("stats-tokens", "≈tokens"),
        }
    }
}
/// Values of one role on a day with runs.
#[derive(Debug)]
struct Point {
    /// Average size, in the chart's unit.
    average: u64,
    /// Runs behind the average.
    runs: u64,
    /// Largest prompt, in the chart's unit.
    longest: u64,
}
/// Missing runs produce no point, rather than a zero-sized prompt.
fn point(stats: Option<&DayStats>, role: Role, measure: Measure) -> Option<Point> {
    let total = stats?.role(role);
    Some(Point {
        average: measure.value(total.chars().checked_div(total.runs())?),
        runs: total.runs(),
        longest: measure.value(total.longest()),
    })
}
/// Plot coordinates: 52..620 horizontally, 20..230 vertically, in a 640×280 view box.
fn x(index: usize, count: usize) -> Result<u128, Error> {
    if count <= 1 {
        return Ok(336);
    }
    let index = u128::try_from(index)?;
    let intervals = u128::try_from(count.saturating_sub(1))?;
    Ok(52 + index.saturating_mul(568) / intervals.max(1))
}
/// A zero-based scale with four intervals and round 1/2/5 steps.
fn scale(maximum: u64) -> u128 {
    let rough = u128::from(maximum).div_ceil(4).max(1);
    let mut magnitude: u128 = 1;
    while magnitude.saturating_mul(10) < rough {
        magnitude = magnitude.saturating_mul(10);
    }
    let step = if rough <= magnitude {
        magnitude
    } else if rough <= magnitude.saturating_mul(2) {
        magnitude.saturating_mul(2)
    } else if rough <= magnitude.saturating_mul(5) {
        magnitude.saturating_mul(5)
    } else {
        magnitude.saturating_mul(10)
    };
    step.saturating_mul(4)
}
/// Converts a bounded value to the chart's vertical coordinate; `top` is at least four.
fn y(value: u128, top: u128) -> u128 {
    230_u128.saturating_sub(value.saturating_mul(210) / top.max(1))
}
/// Thousands use a compact suffix on the axis only, with one decimal for a step of 500 (`1.5k`).
fn tick(value: u128) -> String {
    let (thousands, rest) = (value / 1000, value % 1000);
    if thousands == 0 || !rest.is_multiple_of(100) {
        value.to_string()
    } else if rest == 0 {
        format!("{thousands}k")
    } else {
        format!("{thousands}.{}k", rest / 100)
    }
}
/// Attributes shared by table cells and hoverable points, kept in semantic order.
fn attributes(h: &mut Html, day: Date, role: Role, point: Option<&Point>) {
    h.raw(" data-day=\"")
        .attr(&day.to_string())
        .raw("\" data-role=\"")
        .attr(&role.to_string())
        .raw("\"");
    if let Some(p) = point {
        h.raw(" data-value=\"")
            .attr(&p.average.to_string())
            .raw("\" data-runs=\"")
            .attr(&p.runs.to_string())
            .raw("\" data-longest=\"")
            .attr(&p.longest.to_string())
            .raw("\"");
    }
}
/// The legend preserves role slots even when another role is filtered out.
fn legend(h: &mut Html, roles: &[(usize, Role)]) {
    if roles.len() < 2 {
        return;
    }
    h.raw("<ul class=\"stats-legend\" aria-label=\"Series\">");
    for (slot, role) in roles {
        h.raw("<li class=\"series-")
            .attr(&slot.to_string())
            .raw("\"><span aria-hidden=\"true\"></span>")
            .text(&role.to_string())
            .raw("</li>");
    }
    h.raw("</ul>");
}
/// Horizontal grid lines and neutral axis labels, with at most five y ticks.
fn axes(h: &mut Html, days: &[Date], top: u128) -> Result<(), Error> {
    for i in 0_u128..=4 {
        let value = top.saturating_mul(i) / 4;
        let vertical = y(value, top).to_string();
        h.raw("<line class=\"stats-grid\" x1=\"52\" x2=\"620\" y1=\"")
            .attr(&vertical)
            .raw("\" y2=\"")
            .attr(&vertical)
            .raw("\"></line><text x=\"45\" text-anchor=\"end\" y=\"")
            .attr(&vertical)
            .raw("\">")
            .text(&tick(value))
            .raw("</text>");
    }
    let last = days.len().saturating_sub(1);
    let mut previous = None;
    for tick in 0_usize..=4 {
        let i = last.saturating_mul(tick) / 4;
        if previous == Some(i) {
            continue;
        }
        previous = Some(i);
        if let Some(day) = days.get(i) {
            h.raw("<text y=\"258\" text-anchor=\"middle\" x=\"")
                .attr(&x(i, days.len())?.to_string())
                .raw("\">")
                .text(&day.to_string())
                .raw("</text>");
        }
    }
    Ok(())
}
/// A missing day breaks a path and has no dot.
fn series(
    h: &mut Html,
    days: &[Date],
    stats: &BTreeMap<Date, DayStats>,
    entry: (usize, Role),
    measure: Measure,
    top: u128,
) -> Result<(), Error> {
    let (slot, role) = entry;
    let mut path = String::new();
    let mut connected = false;
    for (i, day) in days.iter().enumerate() {
        if let Some(p) = point(stats.get(day), role, measure) {
            path.push_str(if connected { "L" } else { "M" });
            path.push_str(&x(i, days.len())?.to_string());
            path.push(' ');
            path.push_str(&y(u128::from(p.average), top).to_string());
            path.push(' ');
            connected = true;
        } else {
            connected = false;
        }
    }
    h.raw("<g data-series=\"")
        .attr(&role.to_string())
        .raw("\" class=\"series-")
        .attr(&slot.to_string())
        .raw("\"><path d=\"")
        .attr(&path)
        .raw("\"></path>");
    for (i, day) in days.iter().enumerate() {
        if let Some(p) = point(stats.get(day), role, measure) {
            h.raw("<circle");
            attributes(h, *day, role, Some(&p));
            h.raw(" cx=\"")
                .attr(&x(i, days.len())?.to_string())
                .raw("\" cy=\"")
                .attr(&y(u128::from(p.average), top).to_string())
                .raw("\" r=\"2\"></circle>");
        }
    }
    h.raw("</g>");
    Ok(())
}
/// The complete numbers remain available without JavaScript or colour perception.
fn table(h: &mut Html, days: &[Date], stats: &BTreeMap<Date, DayStats>, roles: &[(usize, Role)], measure: Measure) {
    h.raw("<details><summary>Table</summary><div class=\"stats-table\"><table><caption>Daily average, runs and longest prompt</caption><thead><tr><th>Day</th>");
    for (_, role) in roles {
        h.raw("<th>")
            .text(&role.to_string())
            .raw(" — average / runs / longest</th>");
    }
    h.raw("</tr></thead><tbody>");
    for day in days {
        h.raw("<tr><th scope=\"row\">").text(&day.to_string()).raw("</th>");
        for (_, role) in roles {
            let p = point(stats.get(day), *role, measure);
            h.raw("<td");
            attributes(h, *day, *role, p.as_ref());
            h.raw(">");
            if let Some(p) = p {
                h.text(&format!("{} / {} / {}", p.average, p.runs, p.longest));
            }
            h.raw("</td>");
        }
        h.raw("</tr>");
    }
    h.raw("</tbody></table></div></details>");
}
/// Renders one unit, its stable legend and an accessible equivalent table.
pub(super) fn chart(days: &[Date], stats: &BTreeMap<Date, DayStats>, measure: Measure) -> Result<Markup, Error> {
    let roles: Vec<_> = ROLES
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, role)| stats.values().any(|s| s.role(*role).runs() > 0))
        .map(|(i, role)| (i.saturating_add(1), role))
        .collect();
    let maximum = stats
        .values()
        .flat_map(|s| roles.iter().filter_map(move |(_, role)| point(Some(s), *role, measure)))
        .map(|p| p.average)
        .max()
        .unwrap_or(0);
    let top = scale(maximum);
    let (id, unit) = measure.labels();
    let mut h = Html::new();
    h.raw("<section class=\"stats-chart\" id=\"")
        .attr(id)
        .raw("\"><h2 id=\"")
        .attr(id)
        .raw("-title\">Average prompt per role — ")
        .text(unit);
    if let [(_, role)] = roles.as_slice() {
        h.text(&format!(" ({role})"));
    }
    h.raw("</h2>");
    legend(&mut h, &roles);
    h.raw("<div class=\"stats-canvas\"><svg class=\"stats-plot\" role=\"img\" aria-labelledby=\"")
        .attr(id)
        .raw("-title\" viewBox=\"0 0 640 280\" data-days=\"")
        .attr(&days.iter().map(ToString::to_string).collect::<Vec<_>>().join(","))
        .raw("\">");
    axes(&mut h, days, top)?;
    for entry in &roles {
        series(&mut h, days, stats, *entry, measure, top)?;
    }
    h.raw("<line class=\"stats-crosshair\" hidden y1=\"20\" y2=\"230\"></line></svg><div class=\"stats-tooltip\" role=\"status\" hidden></div></div>");
    if roles.is_empty() {
        h.raw("<p>No runs in this range.</p>");
    }
    table(&mut h, days, stats, &roles, measure);
    h.raw("</section>");
    Ok(h.finish())
}
