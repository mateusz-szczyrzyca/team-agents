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

/// The subject of a notification: one complete task scope or a supervisor's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DeliverySubject {
    /// A notification about a task, linked to its team and task in history.
    Task {
        /// The team of the task.
        team: TeamId,
        /// The task it is about.
        task: TaskId,
    },
    /// A supervisor's report: it names no team or task and is not linked in history.
    Supervisor,
}

impl DeliverySubject {
    /// The team of the task the notification is about, or `None` for a supervisor's report.
    pub(super) fn team(&self) -> Option<&TeamId> {
        match self {
            Self::Task { team, .. } => Some(team),
            Self::Supervisor => None,
        }
    }

    /// The task the notification is about, or `None` for a supervisor's report.
    pub(super) fn task(&self) -> Option<&TaskId> {
        match self {
            Self::Task { task, .. } => Some(task),
            Self::Supervisor => None,
        }
    }
}

/// A notification to deliver.
#[derive(Debug)]
pub(super) struct Delivery {
    /// When it happened.
    pub(super) at: Timestamp,
    /// The rounds the task works for: the history links the notification to them.
    pub(super) rounds: Vec<RoundId>,
    /// What the notification is about.
    pub(super) subject: DeliverySubject,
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
            .subject
            .team()
            .map(std::string::ToString::to_string)
            .unwrap_or_default();
        let task = delivery
            .subject
            .task()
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
                match &delivery.subject {
                    DeliverySubject::Task { team, task } => history.record(Record::Event(Box::new(EventRecord {
                        at: delivery.at,
                        team: team.clone(),
                        rounds: delivery.rounds.clone(),
                        event: HistoryEvent::Notified {
                            task: Some(task.clone()),
                            title: delivery.notification.title().to_owned(),
                            body: delivery.notification.body().to_owned(),
                        },
                    }))),
                    DeliverySubject::Supervisor => {}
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
