//! Accessible SVG line charts and their equivalent daily tables.
use super::usage::ReportedDay;
use super::{Error, ROLES};
use crate::html::{Html, Markup};
use agent_core::kinds::Role;
use agent_core::prompt_stats::{DayStats, SectionName, Totals, estimated_tokens};
use std::collections::{BTreeMap, BTreeSet};
use time::Date;

/// The unit of one chart; characters and tokens never share an axis.
#[derive(Clone, Copy, Debug)]
pub(super) enum Measure {
    /// Unicode scalar values in the prompt.
    Characters,
    /// Approximate model tokens.
    Tokens,
    /// Model tokens as the CLIs reported them.
    Reported,
}
impl Measure {
    /// Applies the core's token estimate where requested.
    fn value(self, chars: u64) -> u64 {
        match self {
            Self::Characters | Self::Reported => chars,
            Self::Tokens => estimated_tokens(chars),
        }
    }
    /// Suffix of the chart's DOM id and displayed unit.
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Characters => ("characters", "characters"),
            Self::Tokens => ("tokens", "≈tokens"),
            Self::Reported => ("tokens", "tokens"),
        }
    }
}
/// What one series plots.
#[derive(Debug)]
pub(super) enum Key {
    /// The prompts of the runs of a role.
    Role(Role),
    /// One section, over the runs that hold it.
    Section(SectionName),
    /// The sections folded into "Other": per day, their characters per run that holds at least one of them.
    Other(BTreeSet<SectionName>),
    /// The reported tokens of the first model call of the runs of a role, over the runs that have a value.
    Usage(Role),
}
impl Key {
    /// The name shown in the legend, the tooltip and the table.
    fn name(&self) -> String {
        match self {
            Self::Role(role) | Self::Usage(role) => role.to_string(),
            Self::Section(name) => name.as_str().to_owned(),
            Self::Other(_) => "Other".to_owned(),
        }
    }
    /// The data attribute that names the series on a dot or a table cell.
    fn attribute(&self) -> &'static str {
        match self {
            Self::Role(_) | Self::Usage(_) => "data-role",
            Self::Section(_) | Self::Other(_) => "data-section",
        }
    }
}
/// The colour of a series: a categorical slot, or the neutral colour of "Other".
#[derive(Clone, Copy, Debug)]
pub(super) enum Colour {
    /// `--series-N`, 1 to 8.
    Slot(usize),
    /// `--text` at half opacity.
    Other,
}
impl Colour {
    /// The CSS class that carries the colour.
    fn class(self) -> String {
        match self {
            Self::Slot(slot) => format!("series-{slot}"),
            Self::Other => "series-other".to_owned(),
        }
    }
}
/// One line of a chart.
#[derive(Debug)]
pub(super) struct Series {
    /// Its colour, kept when a filter hides another series.
    pub(super) colour: Colour,
    /// What it plots.
    pub(super) key: Key,
}
/// Where a chart stands on the page, which decides its heading, title and plot class.
#[derive(Clone, Copy, Debug)]
pub(super) enum Place {
    /// The pair of charts per role.
    Roles,
    /// The pair of charts of the largest sections.
    Overview,
    /// A small chart in the card of one section.
    Card,
    /// The chart of the reported tokens of the first model call per role.
    FirstCall,
}
/// One chart to render.
#[derive(Debug)]
pub(super) struct Spec<'a> {
    /// DOM id without the unit suffix (`stats` gives `stats-characters`).
    pub(super) id: &'a str,
    /// Where the chart stands.
    pub(super) place: Place,
    /// The lines, in legend order.
    pub(super) series: &'a [Series],
    /// The unit of the y axis.
    pub(super) measure: Measure,
}
/// The runs behind a value; "Other" folds sections of different runs and has none of its own.
#[derive(Debug)]
enum Detail {
    /// The runs of a prompt size or a section.
    Sizes {
        /// Runs behind the average.
        runs: u64,
        /// Largest prompt or section, in the chart's unit.
        longest: u64,
    },
    /// The runs of a role with reported tokens.
    Reported {
        /// Runs with a value, behind the average.
        reported: u64,
        /// All runs of the role on the day.
        runs: u64,
    },
}
/// Values of one series on a day with runs.
#[derive(Debug)]
struct Point {
    /// Average size, in the chart's unit.
    average: u64,
    /// Runs and longest, where the series has them.
    detail: Option<Detail>,
}
/// The average of a group in the chart's unit; none when the group has no run.
fn measured(totals: Totals, measure: Measure) -> Option<Point> {
    Some(Point {
        average: measure.value(totals.chars().checked_div(totals.runs())?),
        detail: Some(Detail::Sizes {
            runs: totals.runs(),
            longest: measure.value(totals.longest()),
        }),
    })
}
/// What the charts read: the prompt statistics and the reported tokens per day, both after the filters.
#[derive(Clone, Copy, Debug)]
pub(super) struct Data<'a> {
    /// Prompt statistics per day with runs.
    pub(super) stats: &'a BTreeMap<Date, DayStats>,
    /// Reported tokens per day and role; empty for the charts of prompt sizes.
    pub(super) reported: &'a BTreeMap<Date, ReportedDay>,
}
/// No reported tokens: what the charts of prompt sizes read beside their statistics.
static NO_REPORTS: BTreeMap<Date, ReportedDay> = BTreeMap::new();
impl<'a> Data<'a> {
    /// The prompt statistics alone.
    pub(super) fn sizes(stats: &'a BTreeMap<Date, DayStats>) -> Self {
        Self {
            stats,
            reported: &NO_REPORTS,
        }
    }
}
/// Missing runs produce no point, rather than a zero-sized prompt.
fn point(data: Data<'_>, day: Date, key: &Key, measure: Measure) -> Option<Point> {
    let stats = data.stats.get(&day);
    match key {
        Key::Role(role) => measured(stats?.role(*role), measure),
        Key::Section(name) => measured(stats?.section(name.as_str()), measure),
        Key::Other(names) => {
            let stats = stats?;
            let chars = stats
                .section_totals()
                .filter(|(name, _)| names.contains(*name))
                .fold(0_u64, |sum, (_, totals)| sum.saturating_add(totals.chars()));
            Some(Point {
                average: measure.value(chars.checked_div(stats.runs_holding_any(names))?),
                detail: None,
            })
        }
        Key::Usage(role) => {
            let reported = data.reported.get(&day)?.get(role)?;
            Some(Point {
                average: measure.value(reported.average()?),
                detail: Some(Detail::Reported {
                    reported: reported.runs(),
                    runs: stats.map_or(0, |stats| stats.role(*role).runs()),
                }),
            })
        }
    }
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
fn attributes(h: &mut Html, day: Date, key: &Key, point: Option<&Point>) {
    h.raw(" data-day=\"")
        .attr(&day.to_string())
        .raw("\" ")
        .raw(key.attribute())
        .raw("=\"")
        .attr(&key.name())
        .raw("\"");
    if let Some(p) = point {
        h.raw(" data-value=\"").attr(&p.average.to_string()).raw("\"");
        match &p.detail {
            Some(Detail::Sizes { runs, longest }) => {
                h.raw(" data-runs=\"")
                    .attr(&runs.to_string())
                    .raw("\" data-longest=\"")
                    .attr(&longest.to_string())
                    .raw("\"");
            }
            Some(Detail::Reported { reported, runs }) => {
                h.raw(" data-reported=\"")
                    .attr(&reported.to_string())
                    .raw("\" data-runs=\"")
                    .attr(&runs.to_string())
                    .raw("\"");
            }
            None => {}
        }
    }
}
/// The legend preserves colour slots even when another series is filtered out.
fn legend(h: &mut Html, series: &[Series]) {
    if series.len() < 2 {
        return;
    }
    h.raw("<ul class=\"stats-legend\" aria-label=\"Series\">");
    for line in series {
        h.raw("<li class=\"")
            .attr(&line.colour.class())
            .raw("\"><span aria-hidden=\"true\"></span>")
            .text(&line.key.name())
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
    data: Data<'_>,
    line: &Series,
    measure: Measure,
    top: u128,
) -> Result<(), Error> {
    let mut path = String::new();
    let mut connected = false;
    for (i, day) in days.iter().enumerate() {
        if let Some(p) = point(data, *day, &line.key, measure) {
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
        .attr(&line.key.name())
        .raw("\" class=\"")
        .attr(&line.colour.class())
        .raw("\"><path d=\"")
        .attr(&path)
        .raw("\"></path>");
    for (i, day) in days.iter().enumerate() {
        if let Some(p) = point(data, *day, &line.key, measure) {
            h.raw("<circle");
            attributes(h, *day, &line.key, Some(&p));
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
fn table(h: &mut Html, days: &[Date], data: Data<'_>, spec: &Spec<'_>) {
    let (series, measure) = (spec.series, spec.measure);
    h.raw("<details><summary>Table</summary><div class=\"stats-table\"><table><caption>")
        .raw(match spec.place {
            Place::Roles => "Daily average, runs and longest prompt",
            Place::Overview | Place::Card => "Daily average, runs and longest section",
            Place::FirstCall => "Daily average of the reported tokens, and the runs with a value of all runs",
        })
        .raw("</caption><thead><tr><th>Day</th>");
    for line in series {
        h.raw("<th>").text(&line.key.name()).raw(match line.key {
            Key::Role(_) | Key::Section(_) => " — average / runs / longest</th>",
            Key::Other(_) => " — average per run holding one of them</th>",
            Key::Usage(_) => " — average / runs with a value</th>",
        });
    }
    h.raw("</tr></thead><tbody>");
    for day in days {
        h.raw("<tr><th scope=\"row\">").text(&day.to_string()).raw("</th>");
        for line in series {
            let p = point(data, *day, &line.key, measure);
            h.raw("<td");
            attributes(h, *day, &line.key, p.as_ref());
            h.raw(">");
            if let Some(p) = p {
                match p.detail {
                    Some(Detail::Sizes { runs, longest }) => h.text(&format!("{} / {runs} / {longest}", p.average)),
                    Some(Detail::Reported { reported, runs }) => h.text(&format!(
                        "{} / {reported} of {runs} run{}",
                        p.average,
                        if runs == 1 { "" } else { "s" }
                    )),
                    None => h.text(&p.average.to_string()),
                };
            }
            h.raw("</td>");
        }
        h.raw("</tr>");
    }
    h.raw("</tbody></table></div></details>");
}
/// One series per role that has runs in the range, in the fixed slot order of [`ROLES`].
fn role_series(stats: &BTreeMap<Date, DayStats>) -> Vec<Series> {
    ROLES
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, role)| stats.values().any(|s| s.role(*role).runs() > 0))
        .map(|(i, role)| Series {
            colour: Colour::Slot(i.saturating_add(1)),
            key: Key::Role(role),
        })
        .collect()
}
/// The chart of the average prompt per role in one unit.
pub(super) fn chart(days: &[Date], stats: &BTreeMap<Date, DayStats>, measure: Measure) -> Result<Markup, Error> {
    let series = role_series(stats);
    plot(
        days,
        Data::sizes(stats),
        &Spec {
            id: "stats",
            place: Place::Roles,
            series: &series,
            measure,
        },
    )
}
/// The chart of the reported tokens of the first model call: one series per role with a value in the range, in the
/// fixed slot order of [`ROLES`].
pub(super) fn first_call(
    days: &[Date],
    stats: &BTreeMap<Date, DayStats>,
    reported: &BTreeMap<Date, ReportedDay>,
) -> Result<Markup, Error> {
    let series: Vec<_> = ROLES
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, role)| reported.values().any(|day| day.get(role).is_some_and(|r| r.runs() > 0)))
        .map(|(i, role)| Series {
            colour: Colour::Slot(i.saturating_add(1)),
            key: Key::Usage(role),
        })
        .collect();
    plot(
        days,
        Data { stats, reported },
        &Spec {
            id: "stats-first-call",
            place: Place::FirstCall,
            series: &series,
            measure: Measure::Reported,
        },
    )
}
/// Renders one unit, its legend and an accessible equivalent table.
pub(super) fn plot(days: &[Date], data: Data<'_>, spec: &Spec<'_>) -> Result<Markup, Error> {
    let maximum = days
        .iter()
        .flat_map(|day| {
            spec.series
                .iter()
                .filter_map(move |line| point(data, *day, &line.key, spec.measure))
        })
        .map(|p| p.average)
        .max()
        .unwrap_or(0);
    let top = scale(maximum);
    let (suffix, unit) = spec.measure.labels();
    let id = format!("{}-{suffix}", spec.id);
    let (heading, plot, title) = match spec.place {
        Place::Roles => ("h2", "stats-plot", format!("Average prompt per role — {unit}")),
        Place::Overview => (
            "h2",
            "stats-section-plot",
            format!("Average size of the largest sections — {unit}"),
        ),
        Place::Card => {
            let names: Vec<_> = spec.series.iter().map(|line| line.key.name()).collect();
            ("h4", "stats-section-plot", format!("{} — {unit}", names.join(", ")))
        }
        Place::FirstCall => (
            "h2",
            "stats-usage-plot",
            "Input tokens of the first model call, as the CLIs reported them — average per role".to_owned(),
        ),
    };
    let mut h = Html::new();
    h.raw("<section class=\"stats-chart\" id=\"")
        .attr(&id)
        .raw("\"><")
        .raw(heading)
        .raw(" id=\"")
        .attr(&id)
        .raw("-title\">")
        .text(&title);
    // A chart with one series has no legend: its title names the series.
    match (spec.place, spec.series) {
        (Place::Roles | Place::FirstCall, [line]) => h.text(&format!(" ({})", line.key.name())),
        (Place::Overview, [line]) => h.text(&format!(": {}", line.key.name())),
        (Place::Roles | Place::FirstCall | Place::Overview | Place::Card, _) => &mut h,
    };
    h.raw("</").raw(heading).raw(">");
    legend(&mut h, spec.series);
    h.raw("<div class=\"stats-canvas\"><svg class=\"")
        .raw(plot)
        .raw("\" role=\"img\" aria-labelledby=\"")
        .attr(&id)
        .raw("-title\" viewBox=\"0 0 640 280\" data-days=\"")
        .attr(&days.iter().map(ToString::to_string).collect::<Vec<_>>().join(","))
        .raw("\">");
    axes(&mut h, days, top)?;
    for line in spec.series {
        series(&mut h, days, data, line, spec.measure, top)?;
    }
    h.raw("<line class=\"stats-crosshair\" hidden y1=\"20\" y2=\"230\"></line></svg><div class=\"stats-tooltip\" role=\"status\" hidden></div></div>");
    if spec.series.is_empty() {
        h.raw(match spec.place {
            Place::FirstCall => "<p>No run in this range has a reported value.</p>",
            Place::Roles | Place::Overview | Place::Card => "<p>No runs in this range.</p>",
        });
    }
    table(&mut h, days, data, spec);
    h.raw("</section>");
    Ok(h.finish())
}
