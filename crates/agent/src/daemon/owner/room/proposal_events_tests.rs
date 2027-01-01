//! The proposal events of the exhaustive daemon log catalog, provoked by their real cause: an owner opens a proposal,
//! a vote agrees it and the agreement runs it, so the history holds the opening, the vote and the resolution.
use super::voting::Routed;
use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::daemon::owner::{Client, Message, Owner};
use crate::fixtures::task;
use agent_core::config::Secrets;
use agent_core::decide::control::Authority;
use agent_core::history::MaxTextBytes;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{Command, ControlRequest, Failure, Target};
use agent_core::state::{ProposalId, RoomText};
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{
    DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, Started, TracingReporter,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

/// The configuration of a `consensus_or_human` room of `alpha` and `beta`, each allowed to stop tasks.
const CONSENSUS_ROOM: &str = "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n";

/// Provokes the three proposal events through the owner's real route and adds each one the history holds to `observed`.
/// Failing to find one of them is a failure of the catalog, so the helper panics instead of skipping it.
pub(in crate::daemon::owner) async fn record_proposal_events(observed: &mut BTreeSet<LogEvent>) {
    let daemon = Daemon::new(&pair_state(), None);
    daemon.append_config(CONSENSUS_ROOM);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let run = run_agreed_stop(&mut owner).with_subscriber(dispatch);
    let routed = run.await;
    assert!(
        matches!(routed, Routed::Dispatch(..)),
        "the agreeing vote of beta runs the proposal"
    );
    finish_history(started, &daemon, observed);
}

/// Alpha opens a stop of task 2 and beta agrees to it; returns the route of beta's vote.
async fn run_agreed_stop(owner: &mut Owner) -> Routed {
    let stop = Command::Stop(ControlRequest {
        target: Target::Task(task(2)),
    });
    let id = offer(owner, "alpha", stop)
        .await
        .unwrap()
        .expect("the stop of a task is a proposal in a room of two supervisors");
    vote_on(owner, "beta", &id, "beta agrees").await
}

/// Asks the owner to check `command` as supervisor `by`, as the daemon does for a request of a supervisor.
async fn offer(owner: &mut Owner, by: &str, command: Command) -> Result<Option<ProposalId>, Failure> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    owner
        .handle(Message::CheckAction {
            by: by.parse().unwrap(),
            command,
            reply,
        })
        .await
        .unwrap();
    answer.await.unwrap()
}

/// Casts `by`'s yes on proposal `id` through the route a vote takes.
async fn vote_on(owner: &mut Owner, by: &str, id: &ProposalId, reason: &str) -> Routed {
    owner
        .route_proposal(
            &Client::Cli,
            Command::Vote {
                proposal: id.clone(),
                yes: true,
                reason: RoomText::try_from(reason.to_owned()).unwrap(),
            },
            Authority::Supervisor {
                name: by.parse().unwrap(),
            },
        )
        .await
}

/// Closes the history and adds the proposal events it holds to `observed`, failing when one is missing.
fn finish_history(started: Started, daemon: &Daemon, observed: &mut BTreeSet<LogEvent>) {
    started.writer.close().unwrap();
    let rows = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    for event in [
        LogEvent::ProposalOpened,
        LogEvent::ProposalVoted,
        LogEvent::ProposalResolved,
    ] {
        assert!(
            rows.iter().any(|row| row.event() == event),
            "the history holds {} after the proposal runs",
            event.as_str()
        );
        observed.insert(event);
    }
}
