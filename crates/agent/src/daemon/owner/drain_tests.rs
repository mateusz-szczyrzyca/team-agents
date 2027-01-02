//! The drain asked by a waiting restart: a lease in memory holds queued tasks and pool requests, and ends by itself.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use agent_core::protocol::Reply;
use agent_core::state::{Crew, MergeMode, State, TaskListText, Team};
use agent_core::status::TaskStatus;
use tracing_subscriber::layer::SubscriberExt;

use super::fixture::{Daemon, reviewed_pair_state};
use crate::fixtures::{LIST, at, member, normal, repo, task, team_id};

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
    /// The messages of the events seen so far.
    fn messages(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|fields| fields.get("message").cloned())
            .collect()
    }
}

/// A state of one solo queued task 1 of `claude-1`.
fn solo_queued_state() -> State {
    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// A bus whose queue holds request 1 of `claude-1`'s task 1, and that writes the arguments of every claim to `claims`
/// beside itself.
fn bus_with_one_request(dir: &Path) -> std::path::PathBuf {
    let bus = dir.join("bus");
    std::fs::write(
        &bus,
        r#"#!/bin/sh
case "$*" in
 *helper-list*) printf '%s\n' '[{"id":1,"from":"claude-1","from_task":"task-20261122-120000-aaaa","repo":"team-agents","branch":"main","status":"queued"}]' ;;
 *helper-next*) echo "$*" >> "$(dirname "$0")/claims" ;;
 *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    bus
}

/// The names of the pool workers the daemon claimed a request for, from the bus of `scripts`.
fn claims(scripts: &Path) -> String {
    std::fs::read_to_string(scripts.join("claims")).unwrap_or_default()
}

/// Adds the pool worker `claude-pool` to the tiers of `daemon`.
fn with_pool_worker(daemon: &Daemon) {
    let path = daemon.home.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.replace("[tiers]", "[agents.claude-pool]\ncli = \"claude\"\n[tiers]");
    let text = text.replace(
        "normal = [\"claude-1\", \"claude-2\"]",
        "normal = [\"claude-1\", \"claude-2\"]\nworkers = [\"claude-pool\"]",
    );
    std::fs::write(&path, text).unwrap();
}

#[tokio::test]
async fn a_drain_ends_by_itself_when_its_lease_runs_out() {
    let daemon = Daemon::new(&solo_queued_state(), None);
    daemon.scenario(1, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();

    let reply = owner.drain_for_restart(600).unwrap();
    assert_eq!(
        reply,
        Reply::DrainForRestart { until: at(120) },
        "the lease is capped at 120 seconds"
    );

    {
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
        owner.start_queued().await.unwrap();
    }
    let held = owner.parts.state.find_task(&task(1)).unwrap().member.clone();
    assert_eq!(held.runs().len(), 0, "a queued task starts no run during the drain");
    assert_eq!(held.status(), TaskStatus::Queued);
    assert!(
        events
            .messages()
            .iter()
            .any(|message| message.contains("waits for a restart of the daemon")),
        "the wait is noted: {:?}",
        events.messages()
    );

    daemon.clock.advance(time::Duration::seconds(100));
    let renewed = owner.drain_for_restart(120).unwrap();
    assert_eq!(
        renewed,
        Reply::DrainForRestart { until: at(220) },
        "a new command renews the lease"
    );

    daemon.clock.advance(time::Duration::seconds(120));
    owner.start_queued().await.unwrap();
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.runs().len(),
        1,
        "the queued task starts at the next look once the lease ends"
    );
}

#[tokio::test]
async fn a_drain_holds_a_queued_reviewer_and_a_pool_request() {
    let scripts = tempfile::tempdir().unwrap();
    let bus = bus_with_one_request(scripts.path());
    let daemon = Daemon::new(&reviewed_pair_state(), Some(&bus));
    with_pool_worker(&daemon);
    for n in [1, 2, 3] {
        daemon.scenario(n, "done");
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.drain_for_restart(60).unwrap();

    owner.start_queued().await.unwrap();
    let reviewer = owner.parts.state.find_task(&task(3)).unwrap().member.clone();
    assert_eq!(
        reviewer.runs().len(),
        0,
        "the queued reviewer starts no run during the drain"
    );
    assert_eq!(reviewer.status(), TaskStatus::Queued);

    owner.serve_pool_requests().await.unwrap();
    assert_eq!(
        claims(scripts.path()),
        "",
        "the pool request stays queued during the drain"
    );

    daemon.clock.advance(time::Duration::seconds(60));
    owner.start_queued().await.unwrap();
    assert_eq!(
        owner.parts.state.find_task(&task(3)).unwrap().member.runs().len(),
        1,
        "the queued reviewer starts once the lease ends"
    );
    owner.serve_pool_requests().await.unwrap();
    assert!(
        claims(scripts.path()).contains("claude-pool"),
        "{}",
        claims(scripts.path())
    );
}

#[tokio::test]
async fn a_shorter_renewal_does_not_end_an_active_drain() {
    let daemon = Daemon::new(&solo_queued_state(), None);
    daemon.scenario(1, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.drain_for_restart(120).unwrap();
    let zero = owner.drain_for_restart(0).unwrap();
    assert_eq!(
        zero,
        Reply::DrainForRestart { until: at(120) },
        "a zero lease keeps the lease in force"
    );
    owner.start_queued().await.unwrap();
    let held = owner.parts.state.find_task(&task(1)).unwrap().member.clone();
    assert_eq!(held.runs().len(), 0, "the queued task stays held while the lease lasts");

    daemon.clock.advance(time::Duration::seconds(60));
    let shorter = owner.drain_for_restart(30).unwrap();
    assert_eq!(
        shorter,
        Reply::DrainForRestart { until: at(120) },
        "a shorter renewal keeps the later end"
    );
    owner.start_queued().await.unwrap();
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.runs().len(),
        0,
        "the queued task stays held after a shorter renewal"
    );
}
