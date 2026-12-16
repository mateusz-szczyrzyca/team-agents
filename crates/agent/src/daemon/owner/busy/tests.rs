//! Tests of the owner's slow-step log: which steps are logged, under which name, and what the steps of messages are.

use std::num::NonZeroU32;

use agent_core::protocol::{AnswerRequest, Client, Command, StatusRequest};
use agent_core::state::Timestamp;
use tokio::sync::oneshot;
use tracing_subscriber::layer::SubscriberExt;

use super::{OWNER_BUSY_SECONDS, OwnerStep};
use crate::daemon::owner::Message;
use crate::daemon::owner::fixture::{Daemon, LogEvents, answers, pair_state};
use crate::fixtures::task;

#[tokio::test]
async fn a_step_longer_than_ten_seconds_logs_owner_busy_once_with_its_name() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let started = Timestamp::now(&daemon.clock).unwrap();
    daemon.clock.advance(time::Duration::seconds(11));
    let ended = Timestamp::now(&daemon.clock).unwrap();

    owner.note_busy(OwnerStep::Tick, started, ended);

    let rows = logs.named("owner_busy");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].get("step").map(String::as_str), Some("tick"));
    assert_eq!(rows[0].get("seconds").map(String::as_str), Some("11"));
    assert!(!rows[0].contains_key("command"), "{rows:?}");
}

#[tokio::test]
async fn a_step_of_ten_seconds_or_less_logs_nothing() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let started = Timestamp::now(&daemon.clock).unwrap();
    daemon.clock.advance(time::Duration::seconds(OWNER_BUSY_SECONDS));
    let at_limit = Timestamp::now(&daemon.clock).unwrap();

    owner.note_busy(OwnerStep::Pass, started, at_limit);
    let restarted = Timestamp::now(&daemon.clock).unwrap();
    daemon.clock.advance(time::Duration::seconds(2));
    let ended = Timestamp::now(&daemon.clock).unwrap();
    owner.note_busy(OwnerStep::Tick, restarted, ended);

    assert_eq!(logs.named("owner_busy"), Vec::new());
}

#[tokio::test]
async fn a_slow_request_names_its_command() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let started = Timestamp::now(&daemon.clock).unwrap();
    daemon.clock.advance(time::Duration::seconds(31));
    let ended = Timestamp::now(&daemon.clock).unwrap();

    owner.note_busy(OwnerStep::Request("status"), started, ended);

    let rows = logs.named("owner_busy");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].get("step").map(String::as_str), Some("request"));
    assert_eq!(rows[0].get("command").map(String::as_str), Some("status"));
    assert_eq!(rows[0].get("seconds").map(String::as_str), Some("31"));
}

#[tokio::test]
async fn a_clock_set_back_logs_nothing() {
    let daemon = Daemon::new(&pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let earlier = Timestamp::now(&daemon.clock).unwrap();
    daemon.clock.advance(time::Duration::seconds(30));
    let later = Timestamp::now(&daemon.clock).unwrap();

    owner.note_busy(OwnerStep::Tick, later, earlier);

    assert_eq!(logs.named("owner_busy"), Vec::new());
}

#[test]
fn the_step_of_a_message_is_its_kind() {
    let request = Message::Request {
        client: Client::Cli,
        command: Command::Status(StatusRequest { target: None }),
        reply: oneshot::channel().0,
    };
    let answer = Message::Answer {
        client: Client::Cli,
        request: AnswerRequest {
            task: task(1),
            number: NonZeroU32::MIN,
            answers: answers(&[(1, "ok")]),
        },
        reply: oneshot::channel().0,
    };
    let subscribe = Message::Subscribe {
        team: None,
        reply: oneshot::channel().0,
    };

    assert_eq!(OwnerStep::of(&request), OwnerStep::Request("status"));
    assert_eq!(OwnerStep::of(&request).as_str(), "request");
    assert_eq!(OwnerStep::of(&request).command(), Some("status"));
    assert_eq!(OwnerStep::of(&answer), OwnerStep::Answer);
    assert_eq!(OwnerStep::of(&answer).as_str(), "answer");
    assert_eq!(OwnerStep::of(&subscribe), OwnerStep::Subscribe);
    assert_eq!(OwnerStep::of(&subscribe).as_str(), "subscribe");
}
