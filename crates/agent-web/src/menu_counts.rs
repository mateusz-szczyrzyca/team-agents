//! The live counts shown as round blue badges next to the navigation menu entries.

use std::collections::BTreeSet;

use agent_core::ids::AgentName;
use agent_core::state::State;
use agent_core::status::TaskStatus;

use crate::closed::is_closed;
use crate::html::{Html, Markup};

/// The number of hosts on `/instances` that answer: this host alone today.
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
    pub(crate) const ZERO: Self = Self {
        teams: 0,
        tasks: 0,
        rounds: 0,
        models: 0,
        worktrees: 0,
        instances: 0,
    };
}

/// Live badges include history-only workers; unreadable history retains state counts and logs the cause.
pub(crate) async fn with_pool(home: &agent_runtime::store::Home, state: &State) -> MenuCounts {
    let mut counts = menu_counts(state, ANSWERING_HOSTS);
    let scope = crate::pool_runs::Scope::Running(state.teams().iter().map(|team| team.id().clone()).collect());
    match crate::pool_runs::load(home, state, scope).await {
        Ok(tasks) => counts.tasks = counts.tasks.saturating_add(tasks.len()),
        Err(error) => tracing::warn!(%error, "pool worker counts unavailable; retaining state counts"),
    }
    counts
}

/// Which of the six counted menu entries a badge or fragment belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    pub(crate) fn from_segment(segment: &str) -> Option<Self> {
        match segment {
            "teams" => Some(Self::Teams),
            "tasks" => Some(Self::Tasks),
            "rounds" => Some(Self::Rounds),
            "models" => Some(Self::Models),
            "worktrees" => Some(Self::Worktrees),
            "instances" => Some(Self::Instances),
            _ => None,
        }
    }

    /// Maps a `MENU` entry's path (`/teams`, `/tasks`, …) to its counted badge, or `None` for uncounted entries.
    pub(crate) fn from_menu_path(path: &str) -> Option<Self> {
        path.strip_prefix('/').and_then(Self::from_segment)
    }

    /// The path segment and ID suffix (`teams`, `tasks`, `rounds`, `models`, `worktrees`, `instances`).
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
    pub(crate) const fn count(self, counts: &MenuCounts) -> usize {
        match self {
            Self::Teams => counts.teams,
            Self::Tasks => counts.tasks,
            Self::Rounds => counts.rounds,
            Self::Models => counts.models,
            Self::Worktrees => counts.worktrees,
            Self::Instances => counts.instances,
        }
    }
}

/// Computes the six menu counts from `state` and `hosts`, counting only teams that are not closed.
pub(crate) fn menu_counts(state: &State, hosts: usize) -> MenuCounts {
    let mut teams = 0usize;
    let mut tasks = 0usize;
    let mut rounds = 0usize;
    let mut running_models: BTreeSet<AgentName> = BTreeSet::new();

    for team in state.teams().iter().filter(|team| !is_closed(team)) {
        rounds = rounds.saturating_add(team.rounds().iter().filter(|round| round.is_open()).count());
        let mut team_has_running = false;
        for member in team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers())
        {
            if member.status() == TaskStatus::Running {
                team_has_running = true;
                tasks = tasks.saturating_add(1);
                running_models.insert(member.agent().agent_name());
            }
        }
        if team_has_running {
            teams = teams.saturating_add(1);
        }
    }

    MenuCounts {
        teams,
        tasks,
        rounds,
        models: running_models.len(),
        worktrees: tasks,
        instances: hosts,
    }
}

/// Renders one round count badge; when `count` is zero the span stays in the DOM, empty and `hidden`, so htmx still
/// refreshes it on `load` and `sse:state`.
pub(crate) fn badge_markup(page: CountPage, count: usize) -> Markup {
    let segment = page.segment();
    let count_text = count.to_string();
    let mut html = Html::new();
    html.raw("<span class=\"count-badge\" id=\"count-")
        .attr(segment)
        .raw("\" data-count=\"")
        .text(&count_text)
        .raw("\"");
    if count == 0 {
        html.raw(" hidden");
    }
    html.raw(" hx-get=\"/fragment/count/")
        .attr(segment)
        .raw("\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\">");
    if count > 0 {
        html.text(&count_text);
    }
    html.raw("</span>");
    html.finish()
}

/// What the menu badges show: every count, or, when the state cannot be read, the five counts that come from it as
/// unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuBadges {
    /// Every count is known.
    Counted(MenuCounts),
    /// The state cannot be read: its five counts are unknown, and only the answering hosts are counted.
    StateUnreadable {
        /// Hosts on `/instances` that answer; they do not come from the state.
        instances: usize,
    },
}

impl MenuBadges {
    /// The badge of `page`: its count, or the unknown badge when the count comes from a state that cannot be read.
    pub(crate) fn badge(self, page: CountPage) -> Markup {
        match self {
            Self::Counted(counts) => badge_markup(page, page.count(&counts)),
            Self::StateUnreadable { instances } => match page {
                CountPage::Instances => badge_markup(page, instances),
                CountPage::Teams | CountPage::Tasks | CountPage::Rounds | CountPage::Models | CountPage::Worktrees => {
                    unknown_badge_markup(page)
                }
            },
        }
    }
}

impl From<&MenuCounts> for MenuBadges {
    fn from(counts: &MenuCounts) -> Self {
        Self::Counted(*counts)
    }
}

/// Renders the badge of a count that cannot be known because the state cannot be read: a visible `?` with
/// `data-count="unknown"`, so it is never taken for zero; htmx refreshes it like a counted badge.
fn unknown_badge_markup(page: CountPage) -> Markup {
    let segment = page.segment();
    let mut html = Html::new();
    html.raw("<span class=\"count-badge\" id=\"count-")
        .attr(segment)
        .raw("\" data-count=\"unknown\" title=\"the state cannot be read\" hx-get=\"/fragment/count/")
        .attr(segment)
        .raw("\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\">?</span>");
    html.finish()
}

#[cfg(test)]
mod tests;
