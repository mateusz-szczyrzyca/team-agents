//! Daily prompt size statistics, read on blocking threads and cached by local day.
use crate::html::{Html, Markup};
use agent_core::kinds::{CliKind, Role};
use agent_core::local_time::Zone;
use agent_core::prompt_stats::DayStats;
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::history::{PromptRow, ReadError, Reader};
use agent_runtime::store::Home;
use std::collections::BTreeMap;
use std::sync::Arc;
use time::{Date, OffsetDateTime, format_description::well_known::Rfc3339};
mod chart;
mod filter;

/// Stable categorical order, independent of filters or enum declaration order.
const ROLES: [Role; 6] = [
    Role::Coordinator,
    Role::Member,
    Role::Solo,
    Role::Reviewer,
    Role::Worker,
    Role::Investigator,
];
/// Daily summaries separated by both filter dimensions, including section totals for later charts.
type Daily = BTreeMap<Date, BTreeMap<(Role, CliKind), DayStats>>;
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
        let today = local(now, zone)?.date();
        let previous = self
            .refreshed
            .map(|at| local(at, zone).map(OffsetDateTime::date))
            .transpose()?;
        if let Some(at) = self.refreshed
            && previous == Some(today)
            && now >= at
            && (now.as_utc() - at.as_utc()).whole_seconds() < 60
        {
            return Ok(Arc::clone(&self.days));
        }
        // On rollover reread the previous current day once, including runs added since its last refresh.
        let replace_from = previous.map(|day| day.min(today));
        let from = match replace_from {
            Some(day) => midnight(day, zone)?,
            None => "0000-01-01T00:00:00Z".parse()?,
        };
        let to = midnight(today.next_day().ok_or(Error::Range)?, zone)?;
        let rows = load(from, to)?;
        // The reread days are built aside, so a failure leaves the snapshot as it was.
        let mut fresh = Daily::new();
        for row in rows {
            fresh
                .entry(local(row.at, zone)?.date())
                .or_default()
                .entry((row.role, row.cli))
                .or_default()
                .add(row.role, row.cli, &row.prompt);
        }
        // Copies the closed days only while a render still holds the previous snapshot.
        let days = Arc::make_mut(&mut self.days);
        if let Some(day) = replace_from {
            days.retain(|date, _| *date < day);
        }
        days.extend(fresh);
        self.refreshed = Some(now);
        Ok(Arc::clone(&self.days))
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
/// Merges only matching role/CLI groups, preserving their section totals as well.
fn selected(daily: &Daily, filters: &filter::Filters) -> BTreeMap<Date, DayStats> {
    let mut result = BTreeMap::<Date, DayStats>::new();
    for (day, groups) in daily {
        for ((role, cli), stats) in groups {
            if filters.role.is_none_or(|r| r == *role) && filters.cli.is_none_or(|c| c == *cli) {
                result.entry(*day).or_default().merge(stats);
            }
        }
    }
    result
}
/// Builds the page from a snapshot on the blocking thread.
fn render(daily: &Daily, now: Timestamp, zone: Zone, filters: &filter::Filters) -> Result<Markup, Error> {
    let here = local(now, zone)?;
    let days = dates(here.date(), daily, filters)?;
    let mut selected = selected(daily, filters);
    selected.retain(|day, _| days.first().is_some_and(|first| day >= first) && day <= &here.date());
    let mut h = Html::new();
    h.raw("<h1>Stats</h1>");
    filters.form(&mut h);
    h.raw("<p>Time zone: dashboard local days (current UTC offset ")
        .text(&here.offset().to_string())
        .raw(").</p><div class=\"stats-charts\">");
    h.trusted(&chart::chart(&days, &selected, chart::Measure::Characters)?);
    h.trusted(&chart::chart(&days, &selected, chart::Measure::Tokens)?);
    h.raw("</div><p>≈tokens = characters / 4; measured on these prompts: 1 token ≈ 4.3 characters.</p>");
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
        let (daily, now) = {
            let mut cache = cache.blocking_lock();
            let now = Timestamp::now(&agent_runtime::clock::SystemClock)?;
            let daily = cache.refresh_with(now, zone, |from, to| {
                Reader::open(&home.history_file())?.prompts_between(from, to)
            })?;
            (daily, now)
        };
        render(&daily, now, zone, &filters)
    })
    .await?
}
#[cfg(test)]
mod tests;
