//! Investigation delivery survives domain refusals and daemon restarts.
use super::fixture::{Daemon, pair_state};
use crate::fixtures::{at, investigator, task, team_id};
use agent_core::kinds::Role;
use agent_core::state::{InvestigationRecord, Member, RunEnd};
use agent_core::status::{RunOutcome, TaskStatus};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use tracing_subscriber::layer::SubscriberExt;
/// The structured fields of the events a test looks at, as the subscriber receives them.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The fields of one event.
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

impl Events {
    fn named(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|fields| fields.get("event").map(String::as_str) == Some(name))
            .cloned()
            .collect()
    }
}
fn pending(owner: &super::Owner) -> Vec<serde_json::Value> {
    let state = serde_json::to_value(&owner.parts.state).unwrap();
    state
        .get("pending_investigation_deliveries")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}
async fn answer(owner: &mut super::Owner) -> Result<(), super::OwnerError> {
    let located = owner.locate(&task(3)).unwrap();
    owner
        .investigation_ended(
            &task(3),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            Some("the answer"),
        )
        .await
}
/// An isolated bus boundary whose calls can be inspected without a running daemon.
struct Attempt {
    dir: tempfile::TempDir,
    bus: std::path::PathBuf,
    state: agent_core::state::State,
}

impl Attempt {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bus = dir.path().join("bus");
        std::fs::write(&bus, "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-list) printf '#1 open\\n';;\nsend) printf '%s\\n' \"$@\" >> \"$root/calls\"; printf '[#1 sent]\\n';;\ninv-get) cat \"$root/request.json\";;\n*) printf '%s\\n' \"$@\" >> \"$root/calls\";;\nesac\n").unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut state = pair_state();
        state
            .add_reviewer(
                &team_id(0),
                Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
            )
            .unwrap();
        state
            .team_mut(&team_id(0))
            .unwrap()
            .record_investigation(InvestigationRecord {
                id: std::num::NonZeroU32::MIN,
                task: task(3),
                started: at(0),
                failed_with: vec![],
            });
        let attempt = Self { dir, bus, state };
        attempt.request("running", Some(&task(3)));
        std::fs::write(attempt.dir.path().join("refuse-send"), "3").unwrap();
        std::fs::write(&attempt.bus, r##"#!/bin/sh
set -eu
root=$(dirname "$0")
case "$1" in
inv-list) if [ ! -f "$root/closed" ]; then printf "#1 running\n"; fi;;
inv-get) cat "$root/request.json";;
send) printf "%s\n" "$@" >> "$root/calls"; if [ -f "$root/refuse-send" ]; then exit "$(cat "$root/refuse-send")"; fi; printf "[#1 sent]\n";;
inv-set) printf "%s\n" "$@" >> "$root/calls"; touch "$root/closed";;
esac
"##).unwrap();
        attempt
    }

    fn request(&self, status: &str, assigned: Option<&agent_core::ids::TaskId>) {
        let request = serde_json::json!({"id":1,"from_agent":"claude-2","from_task":task(2),"branch":"main","question":"help","status":status,"inv_task":assigned,"file":self.dir.path().join("answer.md")});
        std::fs::write(
            self.dir.path().join("request.json"),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
    }

    fn calls(&self) -> String {
        match std::fs::read_to_string(self.dir.path().join("calls")) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("bus calls: {error}"),
        }
    }
}

#[tokio::test]
async fn a_refused_answer_does_not_fail_the_owner_and_is_delivered_when_the_bus_takes_it() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let attempt = Attempt::new();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    answer(&mut owner).await.unwrap();
    assert!(attempt.calls().contains("done"));
    assert_eq!(pending(&owner).len(), 1);
    assert_eq!(events.named("investigation_undelivered").len(), 1);
    assert_eq!(events.named("investigation_answered").len(), 0);
    std::fs::remove_file(attempt.dir.path().join("refuse-send")).unwrap();
    std::fs::write(attempt.dir.path().join("calls"), "").unwrap();
    owner.try_pending_investigation_deliveries().await.unwrap();
    assert!(attempt.calls().contains("the answer"));
    assert_eq!(pending(&owner), Vec::<serde_json::Value>::new());
    assert_eq!(events.named("investigation_answered").len(), 1);
}

#[tokio::test]
async fn a_pending_answer_is_delivered_after_a_restart() {
    let attempt = Attempt::new();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, sinks) = daemon.bare_owner().await;
    answer(&mut owner).await.unwrap();
    assert_eq!(pending(&owner).len(), 1);
    drop(owner);
    drop(sinks);
    std::fs::remove_file(attempt.dir.path().join("refuse-send")).unwrap();
    std::fs::write(attempt.dir.path().join("calls"), "").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(pending(&owner).len(), 1);
    owner.try_pending_investigation_deliveries().await.unwrap();
    assert!(attempt.calls().contains("the answer"));
    assert_eq!(pending(&owner), Vec::<serde_json::Value>::new());
    assert_eq!(
        daemon.state().pending_investigation_deliveries(),
        &std::collections::BTreeSet::new()
    );
}

#[tokio::test]
async fn a_refused_failure_notice_does_not_fail_the_owner_and_still_closes_the_request() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let attempt = Attempt::new();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(3)).unwrap();
    let req = owner.parts.bus.inv_open().await.unwrap().remove(0);
    owner
        .fail_investigation(&req, "cannot answer résumé", Some(&located))
        .await
        .unwrap();
    assert!(attempt.calls().contains("failed"));
    assert_eq!(pending(&owner).len(), 1);
    assert!(pending(&owner)[0].to_string().contains("cannot answer résumé"));
    assert_eq!(events.named("investigation_failed").len(), 0);
    std::fs::remove_file(attempt.dir.path().join("refuse-send")).unwrap();
    std::fs::write(attempt.dir.path().join("calls"), "").unwrap();
    owner.try_pending_investigation_deliveries().await.unwrap();
    assert!(attempt.calls().contains("cannot answer résumé"));
    assert_eq!(pending(&owner), Vec::<serde_json::Value>::new());
    assert_eq!(events.named("investigation_failed").len(), 1);
}

#[tokio::test]
async fn a_delivery_refused_on_every_tick_is_warned_once() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let attempt = Attempt::new();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    answer(&mut owner).await.unwrap();
    for code in ["3", "1", "8"] {
        std::fs::write(attempt.dir.path().join("refuse-send"), code).unwrap();
        owner.try_pending_investigation_deliveries().await.unwrap();
    }
    assert_eq!(pending(&owner).len(), 1);
    assert_eq!(events.named("investigation_undelivered").len(), 1);
}

#[tokio::test]
async fn a_pending_delivery_to_an_ended_task_is_dropped() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let attempt = Attempt::new();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    answer(&mut owner).await.unwrap();
    owner
        .move_to(&task(2), &team_id(0), TaskStatus::Running, &mut vec![])
        .unwrap();
    owner
        .move_to(&task(2), &team_id(0), TaskStatus::Done, &mut vec![])
        .unwrap();
    std::fs::write(attempt.dir.path().join("calls"), "").unwrap();
    owner.try_pending_investigation_deliveries().await.unwrap();
    assert_eq!(pending(&owner), Vec::<serde_json::Value>::new());
    assert_eq!(attempt.calls(), "");
    assert_eq!(
        events
            .named("investigation_undelivered")
            .iter()
            .filter(|fields| fields.get("dropped").map(String::as_str) == Some("true"))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_bus_failure_that_is_not_a_refusal_is_still_returned() {
    let attempt = Attempt::new();
    std::fs::write(attempt.dir.path().join("refuse-send"), "1").unwrap();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert!(matches!(answer(&mut owner).await, Err(super::OwnerError::Bus { .. })));
    assert_eq!(pending(&owner), Vec::<serde_json::Value>::new());
}

#[tokio::test]
async fn a_pending_answer_with_a_missing_file_is_retained_without_sending_and_warned_once() {
    let attempt = Attempt::new();
    let daemon = Daemon::new(&attempt.state, Some(&attempt.bus));
    let (mut owner, sinks) = daemon.bare_owner().await;
    answer(&mut owner).await.unwrap();
    let expected_pending = pending(&owner);
    assert_eq!(expected_pending.len(), 1);
    drop(owner);
    drop(sinks);
    std::fs::remove_file(attempt.dir.path().join("answer.md")).unwrap();
    std::fs::remove_file(attempt.dir.path().join("refuse-send")).unwrap();
    std::fs::write(attempt.dir.path().join("calls"), "").unwrap();
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    for _ in 0..3 {
        owner.try_pending_investigation_deliveries().await.unwrap();
    }

    assert_eq!(attempt.calls(), "");
    assert_eq!(pending(&owner), expected_pending);
    assert_eq!(
        daemon.state().pending_investigation_deliveries(),
        owner.parts.state.pending_investigation_deliveries()
    );
    assert_eq!(events.named("investigation_undelivered").len(), 1);
    assert_eq!(events.named("investigation_answered").len(), 0);
}
