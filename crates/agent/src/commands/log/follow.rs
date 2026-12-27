//! The feed of `agent log --follow`: the newest lines of what a scope covers, then every row and every step recorded
//! after them, each once.
//!
//! The rows of the daemon are followed by their database ID. The steps of a run are followed by their number in the
//! run, which the writer allocates in order, so a step is never printed twice and none is skipped, whatever the order
//! of the times of rows and steps. A run is told once, before the first of its steps that is printed.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use agent_core::cli::ActivityEvent;
use agent_core::cli::RunUsage;
use agent_core::history::RunStart;
use agent_core::history::Step;
use agent_core::ids::{AgentName, RoundId, RunId};
use agent_core::local_time::Zone;
use agent_core::log::render::event::{Detail, event_text};
use agent_core::log::{LogEntry, LogEvent};
use agent_core::protocol::{HistoryRun, HistoryUsage};
use agent_core::story::{PromptView, StepView, usage_line};
use agent_runtime::history::{LogFilter, LogWindow, Reader, RunRow};

use super::LogError;
use super::steps::{TimedStep, covered_runs, run_steps};
use super::timeline::{Team, Timeline};

/// The most rows one page of a follow reads; the next page reads the rest.
const PAGE_ROWS: u32 = 1000;

/// What a follow has printed of its scope.
#[derive(Debug)]
pub(crate) struct Feed {
    /// What the follow covers.
    filter: LogFilter,
    /// Whether the steps of the runs are printed.
    steps: StepView,
    /// The ID of the last row of the daemon's log that was read.
    row_cursor: i64,
    /// For each run, the number of the last step that was read.
    step_cursors: BTreeMap<RunId, u32>,
    /// The runs that ended and were read to their last step: they are not read again.
    drained: BTreeSet<RunId>,
    /// The runs whose first line was printed.
    told: BTreeSet<String>,
    /// The runs that rows and steps refer to, by ID.
    runs: BTreeMap<RunId, RunStart>,
    /// The agents of the runs the follow covers: a line names its agent when there are more than one.
    agents: Vec<AgentName>,
    /// The zone the times of what is printed are written in.
    zone: Zone,
    /// Whether the prompt of a run is printed whole after the line of its start.
    prompts: PromptView,
}

impl Feed {
    /// Opens the feed of `filter` as [`Feed::open_in`] does, with the times in the RFC 3339 form.
    ///
    /// # Errors
    /// [`LogError::Read`] when the history cannot be read.
    #[cfg(test)]
    pub(crate) fn open(
        reader: &Reader,
        filter: LogFilter,
        steps: StepView,
        limit: u32,
    ) -> Result<(Self, String), LogError> {
        Self::open_in(reader, filter, steps, limit, Zone::Utc, PromptView::Preview)
    }

    /// Opens the feed of `filter`: the text of its newest `limit` lines, rows and steps together, with every time in
    /// `zone`, and the feed that goes on after them. With [`PromptView::Whole`] the prompt of a run follows the line of
    /// its start.
    ///
    /// # Errors
    /// [`LogError::Read`] when the history cannot be read.
    pub(crate) fn open_in(
        reader: &Reader,
        filter: LogFilter,
        steps: StepView,
        limit: u32,
        zone: Zone,
        prompts: PromptView,
    ) -> Result<(Self, String), LogError> {
        let row_cursor = reader.log_cursor()?;
        let rows = reader.log_rows(&filter, LogWindow::Newest(limit))?;
        let mut feed = Self {
            filter,
            steps,
            row_cursor,
            step_cursors: BTreeMap::new(),
            drained: BTreeSet::new(),
            told: BTreeSet::new(),
            runs: BTreeMap::new(),
            agents: Vec::new(),
            zone,
            prompts,
        };
        feed.row_cursor = rows.iter().map(LogEntry::id).fold(row_cursor, i64::max);
        let covered = feed.covered(reader)?;
        let timed = feed.new_steps(reader, &covered)?;
        let timeline = feed.timeline(reader, &rows, timed)?;
        let mut text = timeline.newest(limit);
        feed.told = timeline.newest_runs(limit);
        // The usage of a run whose end row the text does not show is told after the text, so no usage is lost.
        if limit > 0 {
            let ended = timeline.newest_ended_runs(limit);
            for (run, usage) in &timeline.usage {
                if !ended.contains(run) {
                    text.push_str(&usage_line(run, Some(usage)));
                    text.push('\n');
                }
            }
        }
        Ok((feed, text))
    }

    /// A feed for the daemon's history answers, empty until the first page is applied.
    pub(crate) fn daemon(filter: LogFilter, steps: StepView, zone: Zone, prompts: PromptView) -> Self {
        Self {
            filter,
            steps,
            row_cursor: 0,
            step_cursors: BTreeMap::new(),
            drained: BTreeSet::new(),
            told: BTreeSet::new(),
            runs: BTreeMap::new(),
            agents: Vec::new(),
            zone,
            prompts,
        }
    }

    /// Takes one daemon history answer and returns its steps not read before.
    pub(crate) fn apply_daemon(&mut self, runs: Vec<HistoryRun>, steps: Vec<Step>) -> Vec<TimedStep> {
        let keep = self.steps != StepView::LeftOut
            && !(self.filter.level.is_some() || self.filter.event.is_some() || self.filter.supervisor.is_some());
        for found in runs {
            let run = &found.start.run;
            if found.covered && keep {
                self.agents.extend(found.start.agent.name.parse::<AgentName>().ok());
                if found.ended {
                    self.drained.insert(run.clone());
                }
            }
            self.runs.entry(run.clone()).or_insert(found.start);
        }
        if !keep {
            return Vec::new();
        }
        self.agents.extend(self.filter.agent.clone());
        self.agents.sort();
        self.agents.dedup();
        let mut timed = Vec::new();
        for step in steps {
            let run = step.run.clone();
            let number = step.number.get();
            if self.drained.contains(&run) || number <= self.step_cursors.get(&run).copied().unwrap_or(0) {
                continue;
            }
            self.step_cursors.insert(run.clone(), number);
            if let Some(start) = self.runs.get(&run) {
                let found = TimedStep {
                    at: step.at,
                    run: start.clone(),
                    step,
                };
                timed.extend(Self::wanted(&self.filter, &found).then_some(found));
            }
        }
        timed.sort_by_key(|timed| (timed.at, timed.step.run.clone(), timed.step.number));
        timed
    }

    /// The timeline of a daemon page, with `waits` for the rounds a run end waits for.
    pub(crate) fn daemon_timeline<'a>(
        &self,
        rows: &'a [LogEntry],
        steps: Vec<TimedStep>,
        usage: BTreeMap<RunId, HistoryUsage>,
        waits: BTreeMap<RoundId, String>,
    ) -> Timeline<'a> {
        let mut timeline = Timeline::new_in(rows.iter().collect(), steps, self.agents.clone(), self.zone);
        let mut teams: BTreeMap<_, BTreeMap<RunId, RunStart>> = BTreeMap::new();
        for (id, start) in &self.runs {
            let team = teams.entry(start.team.clone()).or_default();
            team.insert(id.clone(), start.clone());
        }
        timeline.prompts = self.prompts;
        timeline.detail = match self.steps {
            StepView::Whole => Detail::Full,
            _ => Detail::Brief,
        };
        let teams = teams.into_iter().map(|(team, runs)| Team::new(team, runs));
        timeline.teams.extend(teams);
        timeline.usage = usage
            .into_iter()
            .map(|(run, u)| {
                let usage = RunUsage {
                    first_context: u.first_context,
                    last_context: u.last_context,
                    tokens_written: u.tokens_written,
                    cost_usd: u.cost_usd_bits.map(f64::from_bits),
                };
                (run, usage)
            })
            .collect();
        timeline.waits = waits;
        timeline
    }

    /// The text of `timeline`: the newest `limit` lines on the first page, then the page keeping the runs told.
    pub(crate) fn render(&mut self, timeline: &Timeline<'_>, initial: bool, limit: u32) -> String {
        if !initial {
            let mut told = std::mem::take(&mut self.told);
            let text = timeline.page(&mut told);
            self.told = told;
            return text;
        }
        let mut text = timeline.newest(limit);
        self.told = timeline.newest_runs(limit);
        if limit > 0 {
            let ended = timeline.newest_ended_runs(limit);
            for (run, usage) in &timeline.usage {
                if !ended.contains(run) {
                    text.push_str(&usage_line(run, Some(usage)));
                    text.push('\n');
                }
            }
        }
        text
    }

    /// The text of what was recorded since the last page; `waits` tells what a round waits for after a run of it ended.
    ///
    /// # Errors
    /// [`LogError::Read`] when the history cannot be read.
    pub(crate) fn poll(
        &mut self,
        reader: &Reader,
        waits: &mut dyn FnMut(&RoundId) -> String,
    ) -> Result<String, LogError> {
        let rows = reader.log_rows(
            &self.filter,
            LogWindow::After {
                id: self.row_cursor,
                limit: PAGE_ROWS,
            },
        )?;
        self.row_cursor = rows.iter().map(LogEntry::id).fold(self.row_cursor, i64::max);
        let covered = self.covered(reader)?;
        let timed = self.new_steps(reader, &covered)?;
        let mut asked: BTreeMap<RoundId, String> = BTreeMap::new();
        for row in rows.iter().filter(|row| row.event() == LogEvent::RunEnded) {
            for round in row.rounds() {
                asked.entry(round.clone()).or_insert_with(|| waits(round));
            }
        }
        let mut timeline = self.timeline(reader, &rows, timed)?;
        timeline.waits = asked;
        let mut told = std::mem::take(&mut self.told);
        let text = timeline.page(&mut told);
        self.told = told;
        Ok(text)
    }

    /// The runs the follow covers, noted as known; none when it prints no steps.
    fn covered(&mut self, reader: &Reader) -> Result<Vec<RunRow>, LogError> {
        // A level and an event name only the rows of the daemon: no step has either.
        if self.steps == StepView::LeftOut || self.filter.level.is_some() || self.filter.event.is_some() {
            return Ok(Vec::new());
        }
        if self.filter.supervisor.is_some() {
            return Ok(Vec::new());
        }
        let covered = covered_runs(reader, &self.filter)?;
        for row in &covered {
            self.runs.insert(row.start.value.run.clone(), row.start.value.clone());
        }
        let mut names: Vec<AgentName> = self.agents.clone();
        names.extend(self.filter.agent.clone());
        for row in &covered {
            let name = &row.start.value.agent.name;
            match name.parse() {
                Ok(agent) => names.push(agent),
                Err(source) => {
                    // The history validated the name of a run when it wrote it, so a name that does not parse cannot
                    // happen; its steps print without the name.
                    tracing::warn!(%source, %name, "a run of the scope has no agent name a log can show");
                }
            }
        }
        names.sort();
        names.dedup();
        self.agents = names;
        Ok(covered)
    }

    /// The steps of the runs in `covered` that were not read yet, oldest first.
    fn new_steps(&mut self, reader: &Reader, covered: &[RunRow]) -> Result<Vec<TimedStep>, LogError> {
        let mut timed = Vec::new();
        for row in covered {
            let start = &row.start.value;
            if self.drained.contains(&start.run) {
                continue;
            }
            let after = self.step_cursors.get(&start.run).copied().unwrap_or(0);
            for step in run_steps(reader, start)? {
                let number = step.step.number.get();
                if number > after {
                    // A step the filter refuses is passed all the same: it is not read again.
                    self.step_cursors.insert(start.run.clone(), number);
                    if Self::wanted(&self.filter, &step) {
                        timed.push(step);
                    }
                }
            }
            // The end was read before the steps, so a run that had ended has no step left that was not read.
            if row.end.is_some() {
                self.drained.insert(start.run.clone());
            }
        }
        timed.sort_by_key(|timed| (timed.at, timed.step.run.clone(), timed.step.number));
        Ok(timed)
    }

    /// Whether `filter` lets `step` through: its time must be inside `--since` and `--until`, and it must contain the
    /// phrase of `--grep` (any case), as the rows must.
    pub(crate) fn wanted(filter: &LogFilter, step: &TimedStep) -> bool {
        filter.since.is_none_or(|since| step.at >= since)
            && filter.until.is_none_or(|until| step.at <= until)
            && filter.grep.as_deref().is_none_or(|phrase| {
                searchable(&step.step.event)
                    .to_lowercase()
                    .contains(&phrase.to_lowercase())
            })
    }

    /// The text of `rows` and of `steps`, with the start of the run each row refers to.
    fn timeline<'a>(
        &mut self,
        reader: &Reader,
        rows: &'a [LogEntry],
        steps: Vec<TimedStep>,
    ) -> Result<Timeline<'a>, LogError> {
        for row in rows {
            if let Some(run) = row.run()
                && !self.runs.contains_key(run)
                && let Some(found) = reader.run(run)?
            {
                self.runs.insert(run.clone(), found.start.value);
            }
        }
        let mut timeline = Timeline::new_in(rows.iter().collect(), steps, self.agents.clone(), self.zone);
        let mut teams: BTreeMap<_, BTreeMap<RunId, RunStart>> = BTreeMap::new();
        for (id, start) in &self.runs {
            teams
                .entry(start.team.clone())
                .or_default()
                .insert(id.clone(), start.clone());
        }
        timeline.prompts = self.prompts;
        timeline.detail = if self.steps == StepView::Whole {
            Detail::Full
        } else {
            Detail::Brief
        };
        timeline
            .teams
            .extend(teams.into_iter().map(|(team, runs)| Team::new(team, runs)));
        let ids: Vec<RunId> = self.runs.keys().cloned().collect();
        timeline.usage = reader.run_usages(&ids)?;
        Ok(timeline)
    }
}

/// The text of a step that `--grep` looks in: what the step says, whole.
fn searchable(event: &ActivityEvent) -> String {
    match event {
        ActivityEvent::Text(text)
        | ActivityEvent::Command(text)
        | ActivityEvent::Error(text)
        | ActivityEvent::Info(text) => text.clone(),
        ActivityEvent::FileEdit { path } => path.clone(),
        ActivityEvent::BusCall { tool, arguments } => format!("{tool} {arguments}"),
        ActivityEvent::ToolCall { name, summary } => format!("{name} {summary}"),
        // The text the log prints for a result, so that the code and the word it shows are what `--grep` finds.
        ActivityEvent::Ended { .. } => event_text(event, Detail::Full),
        ActivityEvent::Control { .. } => String::new(),
    }
}
