//! The live counts shown as round blue badges next to the navigation menu entries.

use agent_core::state::State;

use crate::html::{Html, Markup};

/// The number of hosts on `/instances` that answer: this host alone today.
#[expect(dead_code, reason = "wired in step 3.2")]
pub(crate) const ANSWERING_HOSTS: usize = 1;

/// The six live counts shown on the dashboard menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct MenuCounts {
    /// Open teams with at least one task in state `running`.
    pub(crate) teams: usize,
    /// Tasks in state `running` across all open teams, workers and reviewers included.
    pub(crate) tasks: usize,
    /// Open rounds of teams that are not closed.
    pub(crate) rounds: usize,
    /// Distinct agents of the tasks in state `running` across open teams.
    pub(crate) models: usize,
    /// Worktrees whose task is in state `running` across open teams.
    pub(crate) worktrees: usize,
    /// Hosts on `/instances` that answer.
    pub(crate) instances: usize,
}

impl MenuCounts {
    /// Every count at zero: used when no state is loaded or before counts are computed.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
    pub(crate) const ZERO: Self = Self {
        teams: 0,
        tasks: 0,
        rounds: 0,
        models: 0,
        worktrees: 0,
        instances: 0,
    };
}

/// Which of the six counted menu entries a badge or fragment belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
pub(crate) enum CountPage {
    /// Running teams (`/teams`).
    Teams,
    /// Running tasks (`/tasks`).
    Tasks,
    /// Open rounds (`/rounds`).
    Rounds,
    /// Distinct running agents (`/models`).
    Models,
    /// Running worktrees (`/worktrees`).
    Worktrees,
    /// Answering hosts (`/instances`).
    Instances,
}

impl CountPage {
    /// Parses the `<page>` path segment of `/fragment/count/<page>`; `None` for any unknown segment.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
    pub(crate) fn from_segment(_segment: &str) -> Option<Self> {
        None
    }

    /// Maps a `MENU` entry's path (`/teams`, `/tasks`, …) to its counted badge, or `None` for uncounted entries.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
    pub(crate) fn from_menu_path(_path: &str) -> Option<Self> {
        None
    }

    /// The path segment and ID suffix (`teams`, `tasks`, `rounds`, `models`, `worktrees`, `instances`).
    #[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
    pub(crate) const fn segment(self) -> &'static str {
        match self {
            Self::Teams => "teams",
            Self::Tasks => "tasks",
            Self::Rounds => "rounds",
            Self::Models => "models",
            Self::Worktrees => "worktrees",
            Self::Instances => "instances",
        }
    }

    /// Picks this page's count from `counts`.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
    pub(crate) const fn count(self, _counts: &MenuCounts) -> usize {
        0
    }
}

/// Computes the six menu counts from `state` and `hosts`, counting only teams that are not closed.
#[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
pub(crate) fn menu_counts(_state: &State, _hosts: usize) -> MenuCounts {
    MenuCounts::ZERO
}

/// Renders one round count badge; when `count` is zero the span stays in the DOM, empty and `hidden`, so htmx still
/// refreshes it on `load` and `sse:state`.
#[cfg_attr(not(test), expect(dead_code, reason = "wired in step 3.2"))]
pub(crate) fn badge_markup(_page: CountPage, _count: usize) -> Markup {
    Html::new().finish()
}

#[cfg(test)]
mod tests;
