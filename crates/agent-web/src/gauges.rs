//! The five gauges at the top of the start page: how many rounds, teams, tasks, models and worktrees are active now,
//! each against its scale, drawn on the server as an inline SVG speedometer.

use std::collections::BTreeSet;

use agent_core::ids::TeamId;
use agent_core::state::{State, Team};
use agent_runtime::settings::Settings;
use agent_runtime::store::Home;

use crate::closed::is_closed;
use crate::current_pauses::settings_reason;
use crate::html::{Html, Markup};
use crate::menu_counts::{ANSWERING_HOSTS, CountPage, menu_counts};
use crate::worktrees::named;

/// The pages that have a gauge, one variant each; the menu's sixth count (instances) has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GaugePage {
    /// Open rounds (`/rounds`).
    Rounds,
    /// Running teams (`/teams`).
    Teams,
    /// Running tasks (`/tasks`).
    Tasks,
    /// Distinct running agents (`/models`).
    Models,
    /// Worktrees of running tasks (`/worktrees`).
    Worktrees,
}

impl GaugePage {
    /// The gauges in the order the section shows them.
    pub(crate) const ALL: [Self; 5] = [Self::Rounds, Self::Teams, Self::Tasks, Self::Models, Self::Worktrees];

    /// The menu count whose number this gauge shows: the gauge never counts on its own.
    pub(crate) const fn count_page(self) -> CountPage {
        match self {
            Self::Rounds => CountPage::Rounds,
            Self::Teams => CountPage::Teams,
            Self::Tasks => CountPage::Tasks,
            Self::Models => CountPage::Models,
            Self::Worktrees => CountPage::Worktrees,
        }
    }
}

/// The number at which a gauge's arc is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scale {
    /// The scale is known; never below the gauge's value.
    Known(usize),
    /// The scale cannot be known (the configuration cannot be read); the arc stays empty.
    Unknown {
        /// Why, without a path: the page may be read from another machine.
        reason: &'static str,
    },
}

/// One gauge: its page, its value and its scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Gauge {
    /// The page the gauge links to and counts for.
    page: GaugePage,
    /// The page's menu count.
    value: usize,
    /// The number the arc is full at.
    scale: Scale,
}

/// The left end of the half circle, where every arc starts: the dial's centre is (60, 60) and its radius 50.
const START: &str = "M 10 60";

/// The grey track: the whole half circle from the left end to the right end, through the top.
const TRACK: &str = "M 10 60 A 50 50 0 0 1 110 60";

/// The dial's centre, x, in SVG units of the `0 0 120 100` view box.
const CENTRE_X: f64 = 60.0;

/// The dial's centre, y, in SVG units: the half circle stands on this line.
const CENTRE_Y: f64 = 60.0;

/// The radius of the track and of the coloured arc, in SVG units; [`START`] and [`TRACK`] are drawn with it.
const RADIUS: f64 = 50.0;

/// The length of the needle from the centre, in SVG units: short of the arc, so that the arc stays visible.
const NEEDLE: f64 = 42.0;

impl GaugePage {
    /// The word under the gauge.
    const fn label(self) -> &'static str {
        match self {
            Self::Rounds => "Rounds",
            Self::Teams => "Teams",
            Self::Tasks => "Tasks",
            Self::Models => "Models",
            Self::Worktrees => "Worktrees",
        }
    }
}

/// The five gauges of `state`, in [`GaugePage::ALL`] order; `models` is the number of agents and investigators of
/// the configuration, or why it is not known. Values are the menu counts; a scale below its value is raised to it.
pub(crate) fn gauges(state: &State, models: Scale) -> [Gauge; 5] {
    let counts = menu_counts(state, ANSWERING_HOSTS);
    let totals = Totals::of(state);
    GaugePage::ALL.map(|page| {
        let value = page.count_page().count(&counts);
        let scale = match page {
            GaugePage::Rounds => Scale::Known(totals.rounds),
            GaugePage::Teams => Scale::Known(totals.teams),
            GaugePage::Tasks => Scale::Known(totals.tasks),
            GaugePage::Models => models,
            GaugePage::Worktrees => Scale::Known(totals.worktrees),
        };
        let scale = match scale {
            Scale::Known(max) => Scale::Known(max.max(value)),
            Scale::Unknown { reason } => Scale::Unknown { reason },
        };
        Gauge { page, value, scale }
    })
}

/// The scales that come from the state: everything of the teams that are not closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Totals {
    /// Rounds of open teams, open or closed.
    rounds: usize,
    /// Teams that are not closed.
    teams: usize,
    /// Members, workers and reviewers of open teams, in any state.
    tasks: usize,
    /// Worktrees the state names for tasks of open teams.
    worktrees: usize,
}

impl Totals {
    /// Counts the totals of `state`.
    fn of(state: &State) -> Self {
        let open: BTreeSet<&TeamId> = state
            .teams()
            .iter()
            .filter(|team| !is_closed(team))
            .map(Team::id)
            .collect();
        let mut totals = Self {
            rounds: 0,
            teams: open.len(),
            tasks: 0,
            worktrees: named(state).iter().filter(|named| open.contains(&named.team)).count(),
        };
        for team in state.teams().iter().filter(|team| !is_closed(team)) {
            totals.rounds = totals.rounds.saturating_add(team.rounds().len());
            totals.tasks = totals
                .tasks
                .saturating_add(team.crew().roster().len())
                .saturating_add(team.reviewers().len());
        }
        totals
    }
}

/// The SVG path of the coloured arc for `fraction` of the half circle, from the left end clockwise; `fraction` is
/// clamped to `0..=1` and a NaN counts as 0, which draws no arc.
pub(crate) fn arc_path(fraction: f64) -> String {
    let fraction = clamped(fraction);
    if fraction > 0.0 {
        let (x, y) = point(fraction, RADIUS);
        format!("{START} A {RADIUS} {RADIUS} 0 0 1 {x:.2} {y:.2}")
    } else {
        START.to_owned()
    }
}

/// `fraction` within `0..=1`; a NaN or a negative fraction is 0.
fn clamped(fraction: f64) -> f64 {
    if fraction > 0.0 { fraction.min(1.0) } else { 0.0 }
}

/// The point at `radius` from the centre, `fraction` (already clamped) of the half circle from the left end.
fn point(fraction: f64, radius: f64) -> (f64, f64) {
    let angle = std::f64::consts::PI * fraction;
    (CENTRE_X - radius * angle.cos(), CENTRE_Y - radius * angle.sin())
}

/// How full the arc of `value` on `scale` is: 0 on an empty or unknown scale.
fn fraction(value: usize, scale: Scale) -> f64 {
    match scale {
        Scale::Known(0) | Scale::Unknown { .. } => 0.0,
        Scale::Known(max) => f64::from(drawable(value)) / f64::from(drawable(max)),
    }
}

/// `count` as a number the arc can be computed with; a count above `u32::MAX` is drawn as `u32::MAX`, so the arc of
/// such a count is only as exact as a drawing needs.
fn drawable(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// The section of the start page with the five gauges.
pub(crate) fn markup(gauges: &[Gauge; 5]) -> Markup {
    let mut html = Html::new();
    html.raw("<section id=\"gauges\" hx-get=\"/fragment/gauges\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\">");
    for gauge in gauges {
        gauge_markup(&mut html, gauge);
    }
    html.raw("</section>");
    html.finish()
}

/// Writes one gauge: a link to its page holding the dial, the label and `N of M`.
fn gauge_markup(html: &mut Html, gauge: &Gauge) {
    let segment = gauge.page.count_page().segment();
    let label = gauge.page.label();
    let value = gauge.value.to_string();
    let max = match gauge.scale {
        Scale::Known(max) => max.to_string(),
        Scale::Unknown { .. } => "unknown".to_owned(),
    };
    let of = match gauge.scale {
        Scale::Known(max) => format!("{value} of {max}"),
        Scale::Unknown { .. } => format!("{value} of ?"),
    };
    html.raw("<a class=\"gauge\" href=\"/")
        .attr(segment)
        .raw("\" data-gauge=\"")
        .attr(segment)
        .raw("\" data-value=\"")
        .attr(&value)
        .raw("\" data-max=\"")
        .attr(&max);
    if let Scale::Unknown { reason } = gauge.scale {
        html.raw("\" title=\"the scale is not known: ").attr(reason);
    }
    html.raw("\"><svg class=\"gauge-dial\" viewBox=\"0 0 120 100\" role=\"img\" aria-label=\"")
        .attr(label)
        .raw(": ")
        .attr(&of)
        .raw("\"><path class=\"gauge-track\" d=\"")
        .raw(TRACK)
        .raw("\"></path>");
    let fraction = fraction(gauge.value, gauge.scale);
    let (x, y) = point(clamped(fraction), NEEDLE);
    html.raw("<path class=\"gauge-arc\" d=\"")
        .attr(&arc_path(fraction))
        .raw("\"></path><line class=\"gauge-needle\" x1=\"60\" y1=\"60\" x2=\"")
        .attr(&format!("{x:.2}"))
        .raw("\" y2=\"")
        .attr(&format!("{y:.2}"))
        .raw("\"></line><text class=\"gauge-value\" x=\"60\" y=\"92\" text-anchor=\"middle\">")
        .text(&value)
        .raw("</text></svg><span class=\"gauge-label\">")
        .text(label)
        .raw("</span><span class=\"gauge-scale\">")
        .text(&of)
        .raw("</span></a>");
}

/// The section of the start page with the five gauges of `state`; the configuration of `home` gives the scale of
/// the models gauge: its agents and investigators, or, when it cannot be read, an unknown scale that says why.
pub(crate) async fn block(home: &Home, state: &State) -> Markup {
    let models = match Settings::load(home).await {
        Ok(settings) => Scale::Known(
            settings
                .config
                .agents()
                .len()
                .saturating_add(settings.config.investigators().len()),
        ),
        Err(error) => Scale::Unknown {
            reason: settings_reason(&error),
        },
    };
    let mut values = gauges(state, models);
    let counts = crate::menu_counts::with_pool(home, state).await;
    for gauge in &mut values {
        if gauge.page == GaugePage::Tasks {
            gauge.value = counts.tasks;
            if let Scale::Known(max) = gauge.scale {
                gauge.scale = Scale::Known(max.max(gauge.value));
            }
        }
    }
    markup(&values)
}

#[cfg(test)]
mod tests;
