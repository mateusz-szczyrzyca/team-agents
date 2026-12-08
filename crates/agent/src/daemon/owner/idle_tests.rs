//! Tests that daemon idle transitions record [`IdleCause`] on the member and in `task_status_changed` logs (R8).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
use agent_core::state::{IdleCause, NewRun, RunEnd};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::run::{FinishedRun, Progress};
use tracing_subscriber::layer::SubscriberExt;

use super::fixture::{Daemon, pair_state, reviewed_pair_state};
use crate::fixtures::{at, run, task};

#[derive(Clone, Default)]
struct LogEvents(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

impl LogEvents {
    fn named(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.get("event").map(String::as_str) == Some(name))
            .cloned()
            .collect()
    }
}

#[tokio::test]
async fn sleeping_run_sets_idle_sleeping_and_logs_cause() {
    let mut state = pair_state();
    state
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Sleeping,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: SLEEPING".to_owned()),
            },
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.idle(), Some(IdleCause::Sleeping));

    let waiting_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("waiting"))
        .expect("task_status_changed row to waiting");
    assert_eq!(waiting_row.get("cause").map(String::as_str), Some("sleeping"));
}

#[tokio::test]
async fn reviewer_between_reviews_sets_idle_next_review() {
    let mut state = reviewed_pair_state();
    state
        .begin_run(
            &task(3),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner
        .finished(
            &task(3),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.idle(), Some(IdleCause::NextReview));

    let waiting_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("waiting"))
        .expect("task_status_changed row to waiting");
    assert_eq!(waiting_row.get("cause").map(String::as_str), Some("next_review"));
}

#[tokio::test]
async fn move_maybe_idle_with_none_clears_stale_cause_on_waiting_to_stopped() {
    let mut state = reviewed_pair_state();
    {
        let (_, mut member) = state.find_task_mut(&task(3)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.set_idle(Some(IdleCause::NextReview));
        member.transition(TaskStatus::Waiting).unwrap();
    }

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    let team_id = owner.locate(&task(3)).unwrap().team;
    let mut protocol_events = Vec::new();
    owner
        .move_maybe_idle(&task(3), &team_id, TaskStatus::Stopped, None, &mut protocol_events)
        .unwrap();

    let member = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), None);

    let stopped_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
        .expect("task_status_changed row to stopped");
    assert_eq!(stopped_row.get("cause"), None);
}

#[test]
fn idle_cause_for_finish_pause_halt_on_stopped_keeps_lead_takeover_cause() {
    use agent_core::kinds::Role;
    use agent_core::state::StopCause;

    use crate::daemon::control::Halt;

    let hung_while_paused = super::idle_cause_for_finish(
        TaskStatus::Stopped,
        Some(Halt::Pause),
        None,
        true,
        &RunEnd::Hung,
        Role::Member,
    );
    assert_eq!(hung_while_paused, Some(IdleCause::HungToLead));

    let failed_while_paused = super::idle_cause_for_finish(
        TaskStatus::Stopped,
        Some(Halt::Pause),
        None,
        false,
        &RunEnd::Reported {
            outcome: RunOutcome::Failed,
        },
        Role::Member,
    );
    assert_eq!(failed_while_paused, Some(IdleCause::WorkToLead));

    let stopped_by_human = super::idle_cause_for_finish(
        TaskStatus::Stopped,
        Some(Halt::Stop),
        None,
        true,
        &RunEnd::Hung,
        Role::Member,
    );
    assert_eq!(stopped_by_human, Some(IdleCause::Stopped(StopCause::Human)));
}
