//! Optional worker-time summaries read together for the rounds of one dashboard page.

use std::collections::BTreeMap;

use agent_core::decide::worker_time::worker_time;
use agent_core::ids::RoundId;
use agent_core::state::Timestamp;
use agent_runtime::history::RunRow;
use agent_runtime::store::Home;

use crate::pool_runs::{LoadError, optional_reader};

/// Reads all requested rounds through one history reader, using the page's clock for ongoing runs.
/// Missing history, unreadable history or an unavailable clock leaves the optional summaries absent.
pub(crate) async fn load(home: &Home, rounds: Vec<RoundId>, now: Option<Timestamp>) -> BTreeMap<RoundId, String> {
    let Some(now) = now else {
        return BTreeMap::new();
    };
    if rounds.is_empty() {
        return BTreeMap::new();
    }
    let path = home.history_file();
    let result = tokio::task::spawn_blocking(move || {
        let mut texts = BTreeMap::new();
        let Some(reader) = optional_reader(&path)? else {
            return Ok::<_, LoadError>(texts);
        };
        for round in rounds {
            let runs = reader.runs_of_round(&round)?;
            let spans: Vec<_> = runs.iter().map(RunRow::span).collect();
            if let Some(text) = worker_time(&spans, now).text() {
                texts.insert(round, text.replacen("workers ", "Worker time: ", 1));
            }
        }
        Ok(texts)
    })
    .await;
    match result {
        Ok(Ok(texts)) => texts,
        Ok(Err(error)) => {
            // Worker time is optional; the rest of the page remains useful without its history.
            tracing::warn!(?error, "worker time history is unavailable");
            BTreeMap::new()
        }
        Err(error) => {
            tracing::warn!(?error, "worker time history reader did not finish");
            BTreeMap::new()
        }
    }
}
