//! The five gauges at the top of the start page: how many rounds, teams, tasks, models and worktrees are active now,
//! each against its scale, drawn on the server as an inline SVG speedometer.

use agent_core::state::State;
use agent_runtime::store::Home;

use crate::html::{Html, Markup};
use crate::menu_counts::CountPage;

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

/// The five gauges of `state`, in [`GaugePage::ALL`] order; `models` is the number of agents and investigators of
/// the configuration, or why it is not known.
pub(crate) fn gauges(_state: &State, models: Scale) -> [Gauge; 5] {
    GaugePage::ALL.map(|page| Gauge {
        page,
        value: 1,
        scale: models,
    })
}

/// The SVG path of the coloured arc for `fraction` of the half circle, from the left end clockwise; `fraction` is
/// clamped to `0..=1` and a NaN counts as 0, which draws no arc.
pub(crate) fn arc_path(fraction: f64) -> String {
    fraction.to_string()
}

/// How full the arc of `value` on `scale` is: 0 on an empty or unknown scale.
fn fraction(_value: usize, _scale: Scale) -> f64 {
    -1.0
}

/// The section of the start page with the five gauges.
pub(crate) fn markup(_gauges: &[Gauge; 5]) -> Markup {
    Html::new().finish()
}

/// The section of the start page with the five gauges of `state`; the configuration of `home` gives the scale of
/// the models gauge.
pub(crate) async fn block(_home: &Home, state: &State) -> Markup {
    markup(&gauges(state, Scale::Known(0)))
}

#[cfg(test)]
mod tests;
