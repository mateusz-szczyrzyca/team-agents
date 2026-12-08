//! Tests that closing a non-running investigation task records `StopCause::Investigation`.

use agent_core::state::{IdleCause, StopCause};
use agent_core::status::TaskStatus;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::owner::fixture::{Daemon, LogEvents, pair_state};
use crate::fixtures::task;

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
    let rows = logs.named("task_status_changed");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].get("to").map(String::as_str), Some("stopped"));
    assert_eq!(rows[0].get("cause").map(String::as_str), Some("investigation"));
}
