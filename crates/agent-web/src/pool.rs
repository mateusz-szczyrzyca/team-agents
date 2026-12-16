//! Pool request metadata and availability from one bus snapshot per page.
use crate::html::{Html, Markup};
use crate::pool_runs::{LoadError, link};
use agent_core::ids::{AgentName, TaskId};
use agent_core::kinds::Role;
use agent_core::state::{State, Timestamp};
use agent_runtime::agentbus::{AgentBus, AgentBusError, DelegationStatus, HelperRecord, HelperVerdict};
use agent_runtime::history::{ReadError, Reader};
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;

/// One configured pool and its optional bus snapshot.
#[derive(Debug)]
pub(crate) struct View {
    /// Workers in configuration order.
    workers: Vec<AgentName>,
    /// All requests, or the failure rendered once on the page.
    records: Result<Vec<HelperRecord>, ReadPoolError>,
}

/// Why the bus snapshot cannot be loaded.
#[derive(Debug, thiserror::Error)]
enum ReadPoolError {
    /// The bus program or configured workers cannot be determined.
    #[error("the settings cannot be read")]
    Settings(#[source] Box<SettingsError>),
    /// The configured bus refused or could not return helper records.
    #[error(transparent)]
    Bus(#[from] AgentBusError),
}

impl Default for View {
    fn default() -> Self {
        Self {
            workers: Vec::new(),
            records: Ok(Vec::new()),
        }
    }
}

impl View {
    /// Reads all request records exactly once, retaining errors for the page warning.
    pub(crate) async fn load(home: &Home) -> Self {
        match Settings::load(home).await {
            Ok(settings) => Self {
                workers: settings.config.worker_agents().to_vec(),
                records: AgentBus::new(
                    settings.config.binaries().agentbus.clone(),
                    home.absolute_root().clone(),
                )
                .helper_records(true)
                .await
                .map_err(ReadPoolError::Bus),
            },
            Err(source) => Self {
                workers: Vec::new(),
                records: Err(ReadPoolError::Settings(Box::new(source))),
            },
        }
    }

    /// Adds the snapshot's error once, while preserving the history-backed page.
    pub(crate) fn warning(&self, html: &mut Html) {
        if let Err(error) = &self.records {
            html.raw("<p>pool: the bus cannot be read (")
                .text(&error.to_string())
                .raw(")</p>");
        }
    }

    /// Adds the request identity and holder's verdict to a worker's agent cell.
    pub(crate) fn detail(&self, html: &mut Html, task: &TaskId) {
        // Snapshot failures are rendered by warning; history rows remain useful without metadata.
        let Ok(records) = &self.records else {
            return;
        };
        let Some(record) = records.iter().find(|record| record.helper_task.as_ref() == Some(task)) else {
            return;
        };
        let rating = match (record.entry.status, record.verdict) {
            (_, Some(HelperVerdict::Used)) => "used",
            (_, Some(HelperVerdict::Corrected)) => "corrected",
            (_, Some(HelperVerdict::Discarded)) => "discarded",
            (DelegationStatus::Done, None) => "not rated yet",
            (DelegationStatus::Queued, None) => "queued",
            (DelegationStatus::Starting | DelegationStatus::Running, None) => "working",
            (DelegationStatus::Failed, None) => "failed",
            (DelegationStatus::Unclear, None) => "unclear, asked back",
        };
        html.text(&format!(" — {} · {rating}", step(record)));
    }

    /// The configured pool's availability and worker-run counts for the preceding day.
    pub(crate) async fn block(&self, home: &Home, state: &State, now: Option<Timestamp>) -> Markup {
        let workers = self.workers.clone();
        let path = home.history_file();
        let counts = tokio::task::spawn_blocking(move || {
            Ok::<_, LoadError>(match crate::pool_runs::optional_reader(&path)? {
                Some(reader) => match now {
                    Some(now) => recent_counts(&reader, &workers, now)?,
                    None => Vec::new(),
                },
                None => vec![0; workers.len()],
            })
        })
        .await
        .map_err(LoadError::Join)
        .and_then(|result| result);
        let mut html = Html::new();
        html.raw("<section id=\"pool\"><h2>Pool</h2>");
        let counts = match counts {
            Ok(counts) => counts,
            Err(error) => {
                html.raw("<p>pool workers: the history cannot be read (")
                    .text(&error.to_string())
                    .raw(")</p>");
                Vec::new()
            }
        };
        html.raw(
            "<table><thead><tr><th>Agent</th><th>Availability</th><th>Requests in 24 hours</th></tr></thead><tbody>",
        );
        for (index, worker) in self.workers.iter().enumerate() {
            html.raw("<tr><td data-label=\"Agent\">");
            link(&mut html, &format!("/model/{worker}"), worker.as_str());
            html.raw("</td><td data-label=\"Availability\">");
            match &self.records {
                // The page warning gives the bus failure; availability must remain unknown.
                Err(_) => html.text("unknown"),
                Ok(records) => match agent_runtime::pool_view::serving(worker, records) {
                    None => html.text("free"),
                    Some(record) => {
                        html.text("serving ");
                        if let Some(found) = state.find_task(&record.entry.from_task) {
                            link(
                                &mut html,
                                &format!("/team/{}", found.team.id()),
                                found.team.id().as_str(),
                            );
                            html.text(&format!(" ({})", step(record)));
                        } else {
                            html.text(&step(record));
                        }
                        &mut html
                    }
                },
            };
            html.raw("</td><td data-label=\"Requests in 24 hours\">");
            html.text(&counts.get(index).map_or_else(|| "unknown".into(), usize::to_string));
            html.raw("</td></tr>");
        }
        html.raw("</tbody></table></section>");
        html.finish()
    }
}

/// A request's step when supplied, otherwise its stable request number.
fn step(record: &HelperRecord) -> String {
    record.entry.step.as_ref().map_or_else(
        || format!("request #{}", record.entry.id.number()),
        |step| format!("step {step}"),
    )
}

/// Counts worker runs, including repeated runs of one task, within the preceding day.
fn recent_counts(reader: &Reader, workers: &[AgentName], now: Timestamp) -> Result<Vec<usize>, ReadError> {
    workers
        .iter()
        .map(|worker| {
            Ok(reader
                .runs_of_agent(worker)?
                .iter()
                .filter(|row| {
                    let elapsed = now.as_utc() - row.start.value.at.as_utc();
                    row.start.value.role == Role::Worker
                        && elapsed >= time::Duration::ZERO
                        && elapsed <= time::Duration::hours(24)
                })
                .count())
        })
        .collect()
}

#[cfg(test)]
mod tests;
