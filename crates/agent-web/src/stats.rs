//! Daily prompt size statistics, read on blocking threads and cached by local day.
use crate::html::{Html, Markup};
use agent_core::kinds::{CliKind, Role};
use agent_core::local_time::Zone;
use agent_core::prompt_stats::{DayStats, SectionName};
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::history::{PromptRow, ReadError, Reader, RunUsageRow};
use agent_runtime::store::Home;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use time::{Date, OffsetDateTime, format_description::well_known::Rfc3339};
mod chart;
mod filter;
mod profiles;
mod usage;
use chart::{Colour, Key, Measure, Place, Series, Spec};
use usage::ReportedDay;

/// Stable categorical order, independent of filters or enum declaration order.
const ROLES: [Role; 6] = [
    Role::Coordinator,
    Role::Member,
    Role::Solo,
    Role::Reviewer,
    Role::Worker,
    Role::Investigator,
];
/// Sections with their own colour slot in the overview; the rest fold into "Other".
const OVERVIEW_SECTIONS: usize = 8;
/// Sections with a card of their own, the largest first.
const SECTION_CARDS: usize = 24;
/// Values per local day, separated by both filter dimensions.
type Grouped<T> = BTreeMap<Date, BTreeMap<(Role, CliKind), T>>;
/// Daily summaries separated by both filter dimensions, including section totals for later charts.
type Daily = Grouped<DayStats>;
/// The reported first-context tokens separated by both filter dimensions.
type Usages = Grouped<usage::Reported>;
/// Failure to read or render daily statistics; internal causes never reach remote clients.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A finite GET choice was not recognised.
    #[error("invalid {0}; allowed values: {1}")]
    Filter(&'static str, &'static str),
    /// Queries are bounded before percent decoding.
    #[error("stats query exceeds 4096 bytes")]
    QueryLength,
    /// The query is not a valid, unambiguous form.
    #[error("cannot decode stats filters")]
    Form(#[source] crate::answers::FormError),
    /// The read-only history query failed.
    #[error("cannot read prompts for daily statistics")]
    History(#[from] ReadError),
    /// A zone-generated RFC 3339 value could not be parsed.
    #[error("cannot resolve the dashboard local day")]
    Local(#[from] time::error::Parse),
    /// The local midnight does not exist in this zone.
    #[error("cannot resolve a local day boundary")]
    Midnight(#[from] agent_core::local_time::TypedTimeError),
    /// The clock or beginning of history exceeds the timestamp range.
    #[error("cannot obtain a stats timestamp")]
    Timestamp(#[from] InvalidTimestamp),
    /// The calendar cannot represent the requested range.
    #[error("stats day range exceeds the supported calendar")]
    Range,
    /// A plot coordinate cannot be represented.
    #[error("cannot represent a stats plot coordinate")]
    Coordinate(#[from] std::num::TryFromIntError),
    /// The owned blocking task did not finish normally.
    #[error("stats reader task failed")]
    Join(#[from] tokio::task::JoinError),
}
impl Error {
    /// Only filter failures are safe to show in a 400 response.
    pub(crate) fn is_filter(&self) -> bool {
        matches!(self, Self::Filter(..) | Self::QueryLength | Self::Form(..))
    }
}
/// Immutable snapshots permit rendering without holding the cache lock.
#[derive(Debug, Default)]
pub(crate) struct SizeCache {
    /// Closed days are retained; the last current day is replaced on refresh.
    days: Arc<Daily>,
    /// Injected clock value of the last successful refresh.
    refreshed: Option<Timestamp>,
    /// The reported tokens of the first model call. Unlike `days`, every due refresh rereads all of its days: a run's
    /// usage is written when the run ends, so a closed day can still gain values.
    usages: Arc<Usages>,
    /// Injected clock value of the last successful refresh of `usages`.
    usages_refreshed: Option<Timestamp>,
    /// Closed-round and ended-run model facts, refreshed to include late completions.
    profiles: profiles::Cache,
}
/// Local date and offset from the same resolver used by all dashboard pages.
fn local(at: Timestamp, zone: Zone) -> Result<OffsetDateTime, Error> {
    Ok(OffsetDateTime::parse(&zone.rfc3339(at), &Rfc3339)?)
}
/// Midnight interpreted by the zone, so DST days need not have 24 hours.
fn midnight(day: Date, zone: Zone) -> Result<Timestamp, Error> {
    Ok(zone.parse_typed(&format!("{day} 00:00:00"))?)
}
impl SizeCache {
    /// Refreshes atomically; failed loads leave both the old data and refresh time intact.
    fn refresh_with(
        &mut self,
        now: Timestamp,
        zone: Zone,
        load: impl FnOnce(Timestamp, Timestamp) -> Result<Vec<PromptRow>, ReadError>,
    ) -> Result<Arc<Daily>, Error> {
        let mut cached = Cached {
            days: &mut self.days,
            refreshed: &mut self.refreshed,
        };
        cached.refresh(
            now,
            zone,
            ClosedDays::Kept,
            load,
            |row| (row.at, row.role, row.cli),
            |stats, row| {
                stats.add(row.role, row.cli, &row.prompt);
            },
        )
    }
}
impl SizeCache {
    /// Refreshes the reported tokens at most every 60 seconds, as [`SizeCache::refresh_with`] does, but rereads all days
    /// on every due refresh ([`ClosedDays::Reread`]): a run's usage is written when the run ends, after midnight for a
    /// run that crosses it.
    fn refresh_usages_with(
        &mut self,
        now: Timestamp,
        zone: Zone,
        load: impl FnOnce(Timestamp, Timestamp) -> Result<Vec<RunUsageRow>, ReadError>,
    ) -> Result<Arc<Usages>, Error> {
        let mut cached = Cached {
            days: &mut self.usages,
            refreshed: &mut self.usages_refreshed,
        };
        cached.refresh(
            now,
            zone,
            ClosedDays::Reread,
            load,
            |(_, at, role, cli, _)| (*at, *role, *cli),
            |reported, (_, _, _, _, usage)| {
                // A run whose stream showed no first model call is a run without a value: it adds nothing.
                if let Some(tokens) = usage.first_context {
                    reported.record(tokens);
                }
            },
        )
    }
}
/// Whether a due refresh keeps the days before the current one or reads them again.
#[derive(Clone, Copy, Debug)]
enum ClosedDays {
    /// A closed day never changes: a run's prompt is written when the run starts.
    Kept,
    /// A closed day may still change: a run's usage is written when the run ends, after midnight for a run that
    /// crosses it. Usage rows are a few numbers per run, so reading all of them again is cheap.
    Reread,
}
/// One day-grouped snapshot of a [`SizeCache`] and the clock value of its last successful refresh.
struct Cached<'a, T> {
    /// The days of the snapshot. A due refresh replaces the current day and keeps the closed days with
    /// [`ClosedDays::Kept`], or replaces all days with [`ClosedDays::Reread`].
    days: &'a mut Arc<Grouped<T>>,
    /// Injected clock value of the last successful refresh.
    refreshed: &'a mut Option<Timestamp>,
}
impl<T: Clone + Default> Cached<'_, T> {
    /// Reloads the current day at most every 60 seconds and, on a rollover, the previous current day once; with
    /// [`ClosedDays::Reread`] every due refresh reloads all days.
    ///
    /// `place` gives a row's start and group, `add` counts the row into its group. A failed load leaves both the old
    /// data and the refresh time intact.
    fn refresh<R>(
        &mut self,
        now: Timestamp,
        zone: Zone,
        closed: ClosedDays,
        load: impl FnOnce(Timestamp, Timestamp) -> Result<Vec<R>, ReadError>,
        place: impl Fn(&R) -> (Timestamp, Role, CliKind),
        add: impl Fn(&mut T, R),
    ) -> Result<Arc<Grouped<T>>, Error> {
        let today = local(now, zone)?.date();
        let previous = self
            .refreshed
            .map(|at| local(at, zone).map(OffsetDateTime::date))
            .transpose()?;
        if let Some(at) = *self.refreshed
            && previous == Some(today)
            && now >= at
            && (now.as_utc() - at.as_utc()).whole_seconds() < 60
        {
            return Ok(Arc::clone(self.days));
        }
        // On rollover reread the previous current day once, including runs added since its last refresh.
        let replace_from = match closed {
            ClosedDays::Kept => previous.map(|day| day.min(today)),
            ClosedDays::Reread => None,
        };
        let from = match replace_from {
            Some(day) => midnight(day, zone)?,
            None => "0000-01-01T00:00:00Z".parse()?,
        };
        let to = midnight(today.next_day().ok_or(Error::Range)?, zone)?;
        let rows = load(from, to)?;
        // The reread days are built aside, so a failure leaves the snapshot as it was.
        let mut fresh = Grouped::<T>::new();
        for row in rows {
            let (at, role, cli) = place(&row);
            add(
                fresh
                    .entry(local(at, zone)?.date())
                    .or_default()
                    .entry((role, cli))
                    .or_default(),
                row,
            );
        }
        match replace_from {
            Some(day) => {
                // Copies the closed days only while a render still holds the previous snapshot.
                let days = Arc::make_mut(self.days);
                days.retain(|date, _| *date < day);
                days.extend(fresh);
            }
            None => *self.days = Arc::new(fresh),
        }
        *self.refreshed = Some(now);
        Ok(Arc::clone(self.days))
    }
}
/// Inclusive local-day range, with empty days retained for line gaps and table rows.
fn dates(today: Date, daily: &Daily, filters: &filter::Filters) -> Result<Vec<Date>, Error> {
    let mut day = match filters.days {
        Some(count) => today
            .checked_sub(time::Duration::days(i64::from(count.saturating_sub(1))))
            .ok_or(Error::Range)?,
        None => daily.first_key_value().map_or(today, |(day, _)| *day),
    };
    let mut result = Vec::new();
    while day <= today {
        result.push(day);
        if day == today {
            break;
        }
        day = day.next_day().ok_or(Error::Range)?;
    }
    Ok(result)
}
/// Whether the role and cli filters let the runs of `role` and `cli` through.
fn admits(filters: &filter::Filters, role: Role, cli: CliKind) -> bool {
    filters.role.is_none_or(|r| r == role) && filters.cli.is_none_or(|c| c == cli)
}
/// Merges only matching role/CLI groups, preserving their section totals as well.
fn selected(daily: &Daily, filters: &filter::Filters) -> BTreeMap<Date, DayStats> {
    let mut result = BTreeMap::<Date, DayStats>::new();
    for (day, groups) in daily {
        for ((role, cli), stats) in groups {
            if admits(filters, *role, *cli) {
                result.entry(*day).or_default().merge(stats);
            }
        }
    }
    result
}
/// The reported tokens of `days` per role, of the groups the filters let through.
fn reported(usages: &Usages, filters: &filter::Filters, days: &[Date]) -> BTreeMap<Date, ReportedDay> {
    let mut result = BTreeMap::<Date, ReportedDay>::new();
    let (Some(first), Some(last)) = (days.first(), days.last()) else {
        return result;
    };
    for (day, groups) in usages.range(*first..=*last) {
        for ((role, cli), totals) in groups {
            if admits(filters, *role, *cli) {
                result.entry(*day).or_default().entry(*role).or_default().merge(*totals);
            }
        }
    }
    result
}
/// The sections of the range by their total characters, the largest first; equal totals by name.
fn ranked_sections(selected: &BTreeMap<Date, DayStats>) -> Vec<SectionName> {
    let mut totals = BTreeMap::<&SectionName, u64>::new();
    for stats in selected.values() {
        for (name, section) in stats.section_totals() {
            let total = totals.entry(name).or_default();
            *total = total.saturating_add(section.chars());
        }
    }
    let mut ranked: Vec<_> = totals.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked.into_iter().map(|(name, _)| name.clone()).collect()
}
/// The eight largest sections of `ranked`, the largest first, and, when there are more, the rest as one "Other" series.
///
/// A section keeps the slot of its place among the eight largest of `unfiltered`, the ranking without the role and cli
/// filters, so that a filter never changes its colour; a section that only the filters lift into the eight takes the
/// lowest slot that no shown section keeps.
fn overview_series(ranked: &[SectionName], unfiltered: &[SectionName]) -> Vec<Series> {
    let shown: Vec<_> = ranked
        .iter()
        .take(OVERVIEW_SECTIONS)
        .enumerate()
        .map(|(rank, name)| {
            let kept = unfiltered.iter().take(OVERVIEW_SECTIONS).position(|n| n == name);
            (rank, name, kept)
        })
        .collect();
    let taken: BTreeSet<usize> = shown.iter().filter_map(|(_, _, kept)| *kept).collect();
    let free = (0..OVERVIEW_SECTIONS).filter(|slot| !taken.contains(slot));
    let lifted = shown
        .iter()
        .filter(|(_, _, kept)| kept.is_none())
        .zip(free)
        .map(|((rank, name, _), slot)| (*rank, *name, slot));
    let mut placed: Vec<_> = shown
        .iter()
        .filter_map(|(rank, name, kept)| kept.map(|slot| (*rank, *name, slot)))
        .chain(lifted)
        .collect();
    placed.sort_by_key(|(rank, _, _)| *rank);
    let mut series: Vec<_> = placed
        .into_iter()
        .map(|(_, name, slot)| Series {
            colour: Colour::Slot(slot.saturating_add(1)),
            key: Key::Section(name.clone()),
        })
        .collect();
    let rest: BTreeSet<_> = ranked.iter().skip(OVERVIEW_SECTIONS).cloned().collect();
    if !rest.is_empty() {
        series.push(Series {
            colour: Colour::Other,
            key: Key::Other(rest),
        });
    }
    series
}
/// Writes a characters and a ≈tokens chart side by side.
fn pair(
    h: &mut Html,
    days: &[Date],
    selected: &BTreeMap<Date, DayStats>,
    id: &str,
    place: Place,
    series: &[Series],
) -> Result<(), Error> {
    h.raw("<div class=\"stats-charts\">");
    for measure in [Measure::Characters, Measure::Tokens] {
        h.trusted(&chart::plot(
            days,
            chart::Data::sizes(selected),
            &Spec {
                id,
                place,
                series,
                measure,
            },
        )?);
    }
    h.raw("</div>");
    Ok(())
}
/// The days a page shows and their statistics.
struct Range {
    /// The local now, whose offset the page states.
    here: OffsetDateTime,
    /// Every local day of the range, oldest first, also those without runs.
    days: Vec<Date>,
    /// The statistics of the days with runs that match the filters.
    selected: BTreeMap<Date, DayStats>,
}
/// The statistics of every role and CLI on `days`: the ranking that gives the overview its colours.
fn unfiltered(daily: &Daily, days: &[Date]) -> BTreeMap<Date, DayStats> {
    let everyone = filter::Filters {
        days: None,
        role: None,
        cli: None,
    };
    let mut stats = selected(daily, &everyone);
    stats
        .retain(|day, _| days.first().is_some_and(|first| day >= first) && days.last().is_some_and(|last| day <= last));
    stats
}
/// The local now, the days of the range and the filtered statistics of those days.
fn range(daily: &Daily, now: Timestamp, zone: Zone, filters: &filter::Filters) -> Result<Range, Error> {
    let here = local(now, zone)?;
    let days = dates(here.date(), daily, filters)?;
    let mut selected = selected(daily, filters);
    selected.retain(|day, _| days.first().is_some_and(|first| day >= first) && day <= &here.date());
    Ok(Range { here, days, selected })
}
/// Builds the filters and the charts per role from a snapshot on the blocking thread.
fn render(daily: &Daily, now: Timestamp, zone: Zone, filters: &filter::Filters) -> Result<Markup, Error> {
    let Range { here, days, selected } = range(daily, now, zone, filters)?;
    let mut h = Html::new();
    h.raw("<h1>Stats</h1>");
    filters.form(&mut h);
    h.raw("<p>Time zone: dashboard local days (current UTC offset ")
        .text(&here.offset().to_string())
        .raw(").</p><div class=\"stats-charts\">");
    h.trusted(&chart::chart(&days, &selected, Measure::Characters)?);
    h.trusted(&chart::chart(&days, &selected, Measure::Tokens)?);
    h.raw("</div><p>≈tokens = characters / 4; measured on these prompts: 1 token ≈ 4.3 characters.</p>");
    Ok(h.finish())
}
/// Builds the chart of the reported input tokens of the first model call, per role.
fn render_usage(
    daily: &Daily,
    usages: &Usages,
    now: Timestamp,
    zone: Zone,
    filters: &filter::Filters,
) -> Result<Markup, Error> {
    let Range { days, selected, .. } = range(daily, now, zone, filters)?;
    let reported = reported(usages, filters, &days);
    let mut h = Html::new();
    h.raw("<div class=\"stats-charts stats-single\">")
        .trusted(&chart::first_call(&days, &selected, &reported)?)
        .raw("</div>")
        .raw(
        "<p>Measured by the CLIs, not estimated: the context of the first model call may include the CLI's own system \
         prompt and tools. Runs without a reported value are left out.</p>",
    );
    Ok(h.finish())
}
/// Builds the overview of the largest sections and a card per section, under the charts per role.
fn render_sections(daily: &Daily, now: Timestamp, zone: Zone, filters: &filter::Filters) -> Result<Markup, Error> {
    let Range { days, selected, .. } = range(daily, now, zone, filters)?;
    let ranked = ranked_sections(&selected);
    let colours = ranked_sections(&unfiltered(daily, &days));
    let mut h = Html::new();
    pair(
        &mut h,
        &days,
        &selected,
        "stats-sections",
        Place::Overview,
        &overview_series(&ranked, &colours),
    )?;
    h.raw("<h2>Sections, the largest first</h2><div class=\"stats-cards\">");
    for (i, name) in ranked.iter().take(SECTION_CARDS).enumerate() {
        let id = format!("stats-section-{}", i.saturating_add(1));
        h.raw("<section class=\"stats-card\" id=\"")
            .attr(&id)
            .raw("\"><h3>")
            .text(name.as_str())
            .raw("</h3>");
        let series = [Series {
            colour: Colour::Slot(1),
            key: Key::Section(name.clone()),
        }];
        pair(&mut h, &days, &selected, &id, Place::Card, &series)?;
        h.raw("</section>");
    }
    h.raw("</div>");
    Ok(h.finish())
}
/// Reads and splits prompts off the async runtime, serialising refreshes per router.
///
/// # Errors
/// [`Error`] identifies invalid filters, history or calendar failures, or a failed reader task.
pub(crate) async fn page(
    home: Home,
    cache: Arc<tokio::sync::Mutex<SizeCache>>,
    zone: Zone,
    query: &str,
) -> Result<Markup, Error> {
    let filters = filter::Filters::parse(query)?;
    tokio::task::spawn_blocking(move || {
        let (daily, usages, profiles, now) = {
            let mut cache = cache.blocking_lock();
            let now = Timestamp::now(&agent_runtime::clock::SystemClock)?;
            // Usages first: a usage row is written after its run, so every run with a usage is in the prompts read
            // next, and no day has more runs with a value than runs.
            let usages = cache.refresh_usages_with(now, zone, |from, to| {
                Reader::open(&home.history_file())?.run_usages_between(from, to)
            })?;
            let daily = cache.refresh_with(now, zone, |from, to| {
                Reader::open(&home.history_file())?.prompts_between(from, to)
            })?;
            let profiles = cache.profiles.refresh_with(now, zone, |from, to| {
                profiles::read(&Reader::open(&home.history_file())?, from, to)
            })?;
            (daily, usages, profiles, now)
        };
        let mut h = Html::new();
        h.trusted(&render(&daily, now, zone, &filters)?)
            .trusted(&render_usage(&daily, &usages, now, zone, &filters)?)
            .trusted(&render_sections(&daily, now, zone, &filters)?)
            .trusted(&profiles::render(&profiles, now, zone, &filters)?);
        Ok(h.finish())
    })
    .await?
}
#[cfg(test)]
mod tests;
