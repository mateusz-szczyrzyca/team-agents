//! Answers `Command::History` from the history file on the connection's task, outside the owner loop.

use std::collections::BTreeMap;
use std::path::Path;

use agent_core::ids::RunId;
use agent_core::log::HistoryRow;
use agent_core::protocol::{Coverage, Failure, FailureKind, HistoryRequest, HistoryRun, HistoryWindow, Reply, RunEnd};
use agent_runtime::history::{LogFilter, LogWindow, ReadError, Reader, RunRow, covered_runs};
use agent_runtime::process::error_chain;

/// The most rows one history page may carry.
const MAX_HISTORY_ROWS: u32 = 1000;
/// The most steps one history answer may carry.
const MAX_HISTORY_STEPS: usize = 256;
/// The most encoded step bytes one history answer may carry; one step is always sent for progress.
const MAX_HISTORY_STEP_BYTES: usize = 2 << 20;
/// The most bytes one encoded history answer may take.
const MAX_HISTORY_ANSWER_BYTES: usize = 4 << 20;

/// Answers one history query read-only from `path`, within the row, step and encoded-answer bounds.
pub(super) async fn answer(path: Option<&Path>, request: HistoryRequest) -> Result<Reply, Failure> {
    let path = path.ok_or_else(|| failure(FailureKind::Internal, "history file not configured"))?;
    let (window, limit) = match request.query.window {
        HistoryWindow::Newest { limit } => (LogWindow::Newest(limit), limit),
        HistoryWindow::After { id, limit } => (LogWindow::After { id, limit }, limit),
        HistoryWindow::Before { id, limit } => (LogWindow::Before { id, limit }, limit),
    };
    if limit > MAX_HISTORY_ROWS {
        let message = format!("a history page carries at most {MAX_HISTORY_ROWS} rows, not {limit}");
        return Err(failure(FailureKind::Invalid, message));
    }
    let filter = LogFilter::from(&request.query);
    let steps = request.query.steps;
    let path = path.to_path_buf();
    let reply = tokio::task::spawn_blocking(move || read_reply(&path, &filter, window, steps.as_ref()))
        .await
        .map_err(|error| failure(FailureKind::Internal, format!("the history read failed: {error}")))??;
    let encoded = serde_json::to_vec(&reply).map_err(|e| encode_failure(&e))?;
    if encoded.len() > MAX_HISTORY_ANSWER_BYTES {
        let message = format!(
            "history answer {} bytes exceeds {MAX_HISTORY_ANSWER_BYTES}; narrow the query or lower -n",
            encoded.len()
        );
        return Err(failure(FailureKind::Invalid, message));
    }
    Ok(reply)
}

fn read_reply(
    path: &Path,
    filter: &LogFilter,
    window: LogWindow,
    steps_query: Option<&BTreeMap<RunId, u32>>,
) -> Result<Reply, Failure> {
    let reader = Reader::open(path).map_err(|error| read_failure(&error))?;
    let rows = reader.log_rows(filter, window).map_err(|error| read_failure(&error))?;
    let mut runs = BTreeMap::new();
    let mut steps = Vec::new();
    let mut bytes = 0usize;
    if let Some(cursors) = steps_query
        && filter.level.is_none()
        && filter.event.is_none()
        && filter.supervisor.is_none()
    {
        'covered: for found in covered_runs(&reader, filter).map_err(|error| read_failure(&error))? {
            let run = found.start.value.run.clone();
            let mut after = cursors.get(&run).copied().unwrap_or(0);
            runs.insert(run.clone(), history_run(found, Coverage::Covered));
            while steps.len() < MAX_HISTORY_STEPS {
                let Some(stored) = reader.step_after(&run, after).map_err(|error| read_failure(&error))? else {
                    break;
                };
                let step = stored.value;
                after = step.number.get();
                let next = bytes.saturating_add(serde_json::to_vec(&step).map_err(|e| encode_failure(&e))?.len());
                if !steps.is_empty() && next > MAX_HISTORY_STEP_BYTES {
                    break 'covered;
                }
                bytes = next;
                steps.push(step);
                if bytes >= MAX_HISTORY_STEP_BYTES {
                    break 'covered;
                }
            }
        }
    }
    for row in &rows {
        if let Some(run) = row.run()
            && !runs.contains_key(run)
            && let Some(found) = reader.run(run).map_err(|error| read_failure(&error))?
        {
            runs.insert(run.clone(), history_run(found, Coverage::RowOnly));
        }
    }
    let ids: Vec<RunId> = runs.keys().cloned().collect();
    let usage = reader.run_usages(&ids).map_err(|error| read_failure(&error))?;
    let usage = usage.into_iter().map(|(run, u)| (run, u.into())).collect();
    Ok(Reply::History {
        rows: rows.iter().map(HistoryRow::from).collect(),
        steps,
        runs: runs.into_values().collect(),
        usage,
        continuation: None,
    })
}

fn history_run(found: RunRow, covered: Coverage) -> HistoryRun {
    HistoryRun {
        start: found.start.value,
        covered,
        ended: RunEnd::from(found.end.is_some()),
    }
}

fn failure(kind: FailureKind, message: impl Into<String>) -> Failure {
    Failure {
        kind,
        message: message.into(),
    }
}

fn read_failure(error: &ReadError) -> Failure {
    let message = format!("cannot read the history: {}", error_chain(error));
    failure(FailureKind::Internal, message)
}

fn encode_failure(error: &serde_json::Error) -> Failure {
    failure(FailureKind::Internal, format!("cannot encode history: {error}"))
}
