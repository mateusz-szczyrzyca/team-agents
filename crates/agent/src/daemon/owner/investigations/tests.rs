//! Tests that closing a non-running investigation task records `StopCause::Investigation`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent_core::state::{IdleCause, StopCause};
use agent_core::status::TaskStatus;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::task;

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

#[tokio::test]
async fn close_investigation_task_sets_idle_investigation_and_logs_cause() {
    let state = pair_state();
    assert_eq!(state.find_task(&task(1)).unwrap().member.status(), TaskStatus::Queued);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    owner.close_investigation_task(&task(1)).await.unwrap();

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::Investigation)));
    let rows: Vec<_> = logs
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|row| row.get("event").map(String::as_str) == Some("task_status_changed"))
        .cloned()
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].get("to").map(String::as_str), Some("stopped"));
    assert_eq!(rows[0].get("cause").map(String::as_str), Some("investigation"));
}
