//! Reports repaired CLI settings before normal and pooled run completion paths diverge.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::clock::SharedClock;
use agent_runtime::harness_prompts::{HarnessPrompts, RenderTextError};
use agent_runtime::notify::{InvalidNotification, Notification, Notifier, NotifyError};
use agent_runtime::run::RunJob;
use tokio::sync::mpsc;

use super::super::notifier::Delivery;
use super::{Owner, error_chain};

/// Whether run settlement still owes the human a generic failure notice.
#[derive(Debug, Clone, Copy)]
pub(super) enum FailureNotice {
    /// No specific failure notice has been sent yet.
    Generic,
    /// Settings reporting already attempted the specific notification.
    SettingsReported,
}

/// Dispatch-time routing survives removal of a task or pooled worker while its CLI runs.
#[derive(Debug)]
pub(super) struct Reporter {
    /// Configured agent name, without the git commit identity suffix.
    agent: String,
    /// Notification wording from the loaded catalog.
    texts: Arc<HarnessPrompts>,
    /// Queue that records ordinary notification deliveries in history.
    notices: mpsc::Sender<Delivery>,
    /// Direct delivery if no routing exists or the queue has closed.
    fallback: Notifier,
    /// The clock used to name the notification file.
    clock: SharedClock,
    /// The run's team, including a pooled worker's requesting team.
    team: Option<TeamId>,
    /// The rounds associated with this run when it was dispatched.
    rounds: Vec<RoundId>,
}

/// Why a settings-change notification could not be delivered.
#[derive(Debug, thiserror::Error)]
enum ReportError {
    /// A catalog variable cannot be constructed.
    #[error("invalid settings notification variable")]
    Variable(#[from] VariablesError),
    /// The catalog text cannot be rendered.
    #[error("cannot render the settings notification")]
    Render(#[from] RenderTextError),
    /// The rendered text is not a valid notification.
    #[error("invalid settings notification")]
    Notification(#[from] InvalidNotification),
    /// The clock cannot name a notification file.
    #[error("cannot time the settings notification")]
    Time(#[from] InvalidTimestamp),
    /// Direct delivery failed after the normal queue became unavailable.
    #[error("cannot deliver the settings notification")]
    Deliver(#[from] NotifyError),
}

impl Reporter {
    /// Captures notification routing before the run can outlive its task's state entry.
    pub(super) fn new(owner: &Owner, task: &TaskId, agent: &str) -> Self {
        Self {
            agent: agent.to_owned(),
            texts: Arc::clone(&owner.parts.texts),
            notices: owner.parts.notices.clone(),
            fallback: owner.parts.notifier.clone(),
            clock: owner.parts.clock.clone(),
            team: owner
                .parts
                .state
                .find_task(task)
                .map(|found| found.team.id().clone())
                .or_else(|| owner.pool_dispatch.run_teams.get(task).cloned()),
            rounds: owner.rounds_of_tasks(std::slice::from_ref(task)),
        }
    }

    /// Records every repaired-settings failure, including a refused launch, and tells the human once.
    pub(super) async fn report(&self, job: &RunJob, files: &[PathBuf]) {
        tracing::error!(
            event = LogEvent::CliSettingsChanged.as_str(),
            task = %job.task,
            run = %job.run,
            agent = %self.agent,
            files = ?files,
            "protected CLI settings changed and were repaired"
        );
        if let Err(error) = self.notify(job, files).await {
            // Notification failures are side effects: they must not replace the original settings failure.
            tracing::error!(
                event = LogEvent::NotificationFailed.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error_chain(&error),
                "cannot deliver the CLI settings notification"
            );
        }
    }

    /// Renders the catalog text and uses the ordinary history-recording queue when available.
    async fn notify(&self, job: &RunJob, files: &[PathBuf]) -> Result<(), ReportError> {
        let paths = files
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let values = Variables::new()
            .with("agent", &self.agent)?
            .with("task", job.task.as_str())?
            .with("files", paths)?;
        let rendered = self.texts.render(HarnessPrompt::NoticeCliSettingsChanged, &values)?;
        let (title, body) = rendered.split_once('\n').unwrap_or((&rendered, ""));
        let notification = Notification::new(title.trim(), body.trim())?;
        let at = Timestamp::now(&self.clock)?;
        let notification = if let Some(team) = &self.team {
            match self.notices.try_send(Delivery {
                at,
                team: team.clone(),
                rounds: self.rounds.clone(),
                task: job.task.clone(),
                notification,
            }) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    // A closing or full queue must not discard the only notice of a settings repair.
                    tracing::debug!(task = %job.task, %error, "delivering settings notification directly");
                    error.into_inner().notification
                }
            }
        } else {
            notification
        };
        self.fallback.notify(at, &notification).await?;
        Ok(())
    }
}
