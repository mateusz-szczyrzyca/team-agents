//! Reports repaired CLI settings before normal and pooled run completion paths diverge.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_core::task_list::TaskList;
use agent_runtime::clock::SharedClock;
use agent_runtime::harness_prompts::{HarnessPrompts, RenderTextError};
use agent_runtime::notify::{InvalidNotification, Notification, Notifier, NotifyError};
use agent_runtime::run::RunJob;
use tokio::sync::mpsc;

use super::super::notice::{NoticeContext, NoticeKind, TaskWords, TaskWordsError, layout_notification};
use super::super::notifier::{Delivery, DeliverySubject};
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
    /// Human-readable context retained even if the task or requesting team disappears.
    details: Option<NoticeDetails>,
    /// Host zone for the time of the settings failure.
    zone: Zone,
}

/// The owned task context needed by the standard notification layout.
#[derive(Debug)]
struct NoticeDetails {
    /// Repository displayed in the notification title and header.
    repo: String,
    /// Task title and brief as they were when the run was dispatched.
    list: TaskList,
    /// Assigned item, if the task has one.
    item: Option<String>,
    /// Solo runs omit the team header, matching other task notices.
    show_team: bool,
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
    /// The task's title and brief cannot be rendered.
    #[error("cannot render the settings notification task context")]
    Words(#[from] TaskWordsError),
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
        let found = owner.parts.state.find_task(task);
        let team = found
            .map(|found| found.team.id().clone())
            .or_else(|| owner.pool_dispatch.run_teams.get(task).cloned());
        let details = team
            .as_ref()
            .and_then(|id| owner.parts.state.team(id))
            .map(|team| NoticeDetails {
                repo: team.repo().as_str().to_owned(),
                list: team.task_list().list().clone(),
                item: found.and_then(|found| super::item_line_of_task(found.team, found.role, found.member)),
                show_team: team.crew().coordinator().is_some(),
            });
        Self {
            agent: agent.to_owned(),
            texts: Arc::clone(&owner.parts.texts),
            notices: owner.parts.notices.clone(),
            fallback: owner.parts.notifier.clone(),
            clock: owner.parts.clock.clone(),
            team,
            rounds: owner.rounds_of_tasks(std::slice::from_ref(task)),
            details,
            zone: owner.parts.zone,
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
        let at = Timestamp::now(&self.clock)?;
        let notification = if let Some(details) = &self.details {
            let context = NoticeContext {
                repo: &details.repo,
                agent: &self.agent,
                cli: Some(job.cli),
                model: job.model.as_ref().map(agent_core::config::ModelName::as_str),
                time: at,
                offset: self.zone,
                task: &job.task,
                team: self.team.as_ref().filter(|_| details.show_team),
                pr: None,
                words: TaskWords::rendered(&details.list, details.item.clone(), &job.task, &self.texts)?,
            };
            layout_notification(NoticeKind::Failed, &context, &rendered)?
        } else {
            // An orphan with no task or requesting-team context must still report the repair.
            let (title, body) = rendered.split_once('\n').unwrap_or((&rendered, ""));
            Notification::new(title.trim(), body.trim())?
        };
        let notification = if let Some(team) = &self.team {
            match self.notices.try_send(Delivery {
                at,
                rounds: self.rounds.clone(),
                subject: DeliverySubject::Task {
                    team: team.clone(),
                    task: job.task.clone(),
                },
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
