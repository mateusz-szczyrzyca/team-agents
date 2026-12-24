//! Tests of the owner's slow-step log: which steps are logged, under which name, and what the steps of messages are.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use agent_core::ids::Clock;
use agent_core::protocol::{AnswerRequest, Client, Command, StatusRequest};
use agent_core::state::Timestamp;
use agent_runtime::clock::SharedClock;
use time::UtcDateTime;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tracing_subscriber::layer::SubscriberExt;

use super::OwnerStep;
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
    daemon.clock.advance(time::Duration::seconds(10));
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
        authority: agent_core::decide::control::Authority::Legacy,
        client: Client::Cli,
        command: Command::Status(StatusRequest { target: None }),
        reply: oneshot::channel().0,
    };
    let answer = Message::Answer {
        authority: agent_core::decide::control::Authority::Legacy,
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

/// A clock that moves eleven seconds on every reading, so every step the loop times is longer than the limit.
struct ElevenSecondClock(AtomicI64);

impl Clock for ElevenSecondClock {
    fn now(&self) -> UtcDateTime {
        let secs = self.0.fetch_add(11, Ordering::SeqCst);
        UtcDateTime::from_unix_timestamp(1_762_992_000 + secs).expect("a representable test time")
    }
}

#[tokio::test]
async fn the_loop_logs_its_pass_and_a_slow_request_by_its_command() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.clock = SharedClock::new(ElevenSecondClock(AtomicI64::new(0)));
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (tx, rx) = mpsc::channel(8);
    let handle = tokio::spawn(owner.run(rx));
    let (reply, answer) = oneshot::channel();
    tx.send(Message::Request {
        authority: agent_core::decide::control::Authority::Legacy,
        client: Client::Cli,
        command: Command::Status(StatusRequest { target: None }),
        reply,
    })
    .await
    .expect("the owner's inbox is open");
    assert!(
        answer.await.expect("the owner answers the status request").is_ok(),
        "the status request is answered"
    );
    drop(tx);
    handle.await.expect("owner task joined").expect("owner exited cleanly");

    let rows = logs.named("owner_busy");
    let step = |name: &str| {
        rows.iter()
            .find(|row| row.get("step").map(String::as_str) == Some(name))
    };
    assert!(step("pass").is_some(), "{rows:?}");
    let request = step("request").expect("the slow request is logged as owner_busy");
    assert_eq!(request.get("command").map(String::as_str), Some("status"), "{rows:?}");
}

#[tokio::test]
async fn the_loop_logs_its_tick_and_its_gate_answer_steps() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.clock = SharedClock::new(ElevenSecondClock(AtomicI64::new(0)));
    // A finished gate answer that the owner does not track: the loop still times it as a gate_answer step.
    owner.gate_answers.spawn(async {});
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (tx, rx) = mpsc::channel(8);
    let handle = tokio::spawn(owner.run(rx));
    // The loop runs while the inbox stays open, so its ready branches (the first tick and the gate answer) are reached in a few turns.
    let has = |name: &str| {
        logs.named("owner_busy")
            .iter()
            .any(|row| row.get("step").map(String::as_str) == Some(name))
    };
    let mut turns = 0;
    while !(has("tick") && has("gate_answer")) {
        assert!(turns < 500, "the loop did not log its tick and gate answer steps");
        turns += 1;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(tx);
    handle.await.expect("owner task joined").expect("owner exited cleanly");
}
