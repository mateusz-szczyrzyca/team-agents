//! Refreshes pool worker quality from recent request outcomes and holder ratings.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use agent_core::decide::worker_quality::{self, Judged, Outcome};
use agent_core::ids::AgentName;
use agent_core::log::LogEvent;
use agent_core::state::Timestamp;
use agent_runtime::agentbus::HelperVerdict;
use agent_runtime::history::{Reader, WorkerRequestOutcome};
use agent_runtime::process::error_chain;

use super::Owner;

/// Minimum time between refresh attempts, including failed reads, in minutes.
const POOR_REFRESH_MINUTES: i64 = 10;

impl Owner {
    /// Refreshes the pool judgement when its cached evidence is due.
    pub(super) async fn refresh_poor_workers(&mut self, now: Timestamp) {
        let settings = self.parts.settings.config.workers();
        let (last, percent) = (settings.judge_last(), settings.poor_percent());
        if last == 0
            || self
                .pool_dispatch
                .poor_checked
                .is_some_and(|checked| (now.as_utc() - checked.as_utc()).whole_minutes() < POOR_REFRESH_MINUTES)
        {
            return;
        }
        // A failed evidence read keeps the current judgement and is retried at the same bounded interval.
        self.pool_dispatch.poor_checked = Some(now);
        let workers = self.parts.settings.config.worker_agents();
        let newest = match usize::try_from(last) {
            Ok(last) => last.saturating_mul(workers.len()).saturating_mul(4),
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), error = %error_chain(&error),
                    "the worker judgement history window exceeds platform capacity");
                return;
            }
        };
        let Some(rows) = read_outcomes(&self.parts.store.home().history_file(), newest).await else {
            return;
        };
        let mut outcomes = Vec::new();
        for row in rows {
            if let (Some(worker), Some(judged)) = (
                workers.iter().find(|worker| worker.as_str() == row.worker),
                worker_quality::judged(&row.outcome),
            ) {
                outcomes.push(Outcome {
                    worker: worker.clone(),
                    request: row.request,
                    judged,
                });
            }
        }
        let records = match self.parts.bus.helper_records(true).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::BusDown.as_str(), error = %error_chain(&error),
                    "the holder ratings for pool worker judgement cannot be read");
                return;
            }
        };
        let rated_bad: BTreeSet<_> = records
            .into_iter()
            .filter_map(|record| match record.verdict {
                Some(HelperVerdict::Corrected | HelperVerdict::Discarded) => Some(record.entry.id.to_string()),
                Some(HelperVerdict::Used) | None => None,
            })
            .collect();
        let poor = worker_quality::poor_workers(&outcomes, &rated_bad, last, percent);
        let counts = result_counts(&outcomes, &rated_bad, last);
        let change = self.pool_dispatch.turns.set_poor(poor);
        for (event, workers) in [
            (LogEvent::WorkerDeprioritised, change.deprioritised),
            (LogEvent::WorkerRestored, change.restored),
        ] {
            for worker in workers {
                // A restored worker may have no remaining judged evidence in the bounded history window.
                let (bad, judged) = counts.get(&worker).copied().unwrap_or_default();
                tracing::info!(event = event.as_str(), worker = %worker, bad, judged,
                    "the pool worker judgement changed");
            }
        }
    }
}

/// Reads the history away from the daemon loop; unreadable evidence leaves its prior judgement intact.
async fn read_outcomes(path: &Path, newest: usize) -> Option<Vec<WorkerRequestOutcome>> {
    let path = path.to_path_buf();
    match tokio::task::spawn_blocking(move || {
        Reader::open(&path).and_then(|reader| reader.worker_request_outcomes(newest))
    })
    .await
    {
        Ok(Ok(rows)) => Some(rows),
        Ok(Err(error)) => {
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), error = %error_chain(&error),
                "the pool worker outcomes cannot be read from history");
            None
        }
        Err(error) => {
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), error = %error_chain(&error),
                "the pool worker history reader did not complete");
            None
        }
    }
}

/// Bad and judged counts from the same latest-result windows used by the pure decision.
fn result_counts(outcomes: &[Outcome], rated_bad: &BTreeSet<String>, last: u32) -> BTreeMap<AgentName, (u32, u32)> {
    let mut counts = BTreeMap::new();
    for outcome in outcomes.iter().rev() {
        let (bad, judged) = counts.entry(outcome.worker.clone()).or_insert((0_u32, 0_u32));
        if *judged < last {
            *judged = judged.saturating_add(1);
            if outcome.judged == Judged::Bad || rated_bad.contains(&outcome.request) {
                *bad = bad.saturating_add(1);
            }
        }
    }
    counts
}
