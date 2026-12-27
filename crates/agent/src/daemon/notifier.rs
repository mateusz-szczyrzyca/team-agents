//! The notifier: delivers the notifications the owner asks for, so that a slow command never holds up the state.

use agent_core::history::{EventRecord, HistoryEvent, Record};
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::state::Timestamp;
use agent_runtime::history::History;
use agent_runtime::notify::{Notification, Notifier};
use tokio::sync::mpsc;

use agent_runtime::process::error_chain;

/// How many notifications may wait for delivery; more are dropped and logged.
pub(super) const QUEUE: usize = 256;

/// A notification to deliver.
#[derive(Debug)]
pub(super) struct Delivery {
    /// When it happened.
    pub(super) at: Timestamp,
    /// The team of the task; none when the notification names no team, such as a supervisor's report.
    pub(super) team: Option<TeamId>,
    /// The rounds the task works for: the history links the notification to them.
    pub(super) rounds: Vec<RoundId>,
    /// The task it is about; none when the notification is about no task.
    pub(super) task: Option<TaskId>,
    /// What to tell.
    pub(super) notification: Notification,
}

/// Delivers what arrives on `queue` until it is closed and empty.
///
/// A notification that cannot be rendered or delivered is logged and goes no further: it tells the human about
/// something that already happened, and the daemon does not stop for it.
pub(super) async fn run(mut queue: mpsc::Receiver<Delivery>, notifier: Notifier, history: History) {
    while let Some(delivery) = queue.recv().await {
        let rounds = delivery
            .rounds
            .iter()
            .map(RoundId::as_str)
            .collect::<Vec<_>>()
            .join(",");
        // A notification about a team carries the team, its rounds and its task into the log and the history; a
        // supervisor's report names no team, so the file itself is the whole record of it.
        let team = delivery
            .team
            .as_ref()
            .map(std::string::ToString::to_string)
            .unwrap_or_default();
        let task = delivery
            .task
            .as_ref()
            .map(std::string::ToString::to_string)
            .unwrap_or_default();
        let delivery_span = tracing::error_span!(
            "notification",
            team = %team,
            rounds = %rounds,
            task = %task
        );
        match notifier.notify(delivery.at, &delivery.notification).await {
            Ok(file) => {
                tracing::info!(
                    parent: &delivery_span,
                    event = agent_core::log::LogEvent::NotificationSent.as_str(),
                    task = %task,
                    file = %file.display(),
                    "notification written"
                );
                if let (Some(team), Some(task)) = (&delivery.team, &delivery.task) {
                    history.record(Record::Event(Box::new(EventRecord {
                        at: delivery.at,
                        team: team.clone(),
                        rounds: delivery.rounds.clone(),
                        event: HistoryEvent::Notified {
                            task: Some(task.clone()),
                            title: delivery.notification.title().to_owned(),
                            body: delivery.notification.body().to_owned(),
                        },
                    })));
                }
            }
            Err(error) => {
                tracing::error!(
                    parent: &delivery_span,
                    event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "cannot deliver a notification"
                );
            }
        }
    }
}
