//! Turn assignment and sequential turn tests for room commands.
use super::*;
use crate::daemon::owner::{
    Authority, Message,
    fixture::{Daemon, Sinks},
};
use agent_core::{
    history::MaxTextBytes,
    state::{RoomAuthor, RoomKind, State},
};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, Started, TracingReporter};
use std::sync::Arc;

async fn setup_turn_test() -> (Daemon, Owner, Sinks, Started) {
    let state = State::new();
    let daemon = Daemon::new(&state, None);
    // Configure with two supervisors as described in the plan
    daemon.append_config(
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"lead\"\nlead_hours = 168\n[supervisors.zeta]\ncli = \"claude\"\n[supervisors.alpha]\ncli = \"claude\"\n",
    );
    let (mut owner, sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    (daemon, owner, sinks, started)
}

async fn ask(owner: &mut Owner, request: RoomRequest, authority: Authority) -> Result<Reply, Failure> {
    let (reply, result) = tokio::sync::oneshot::channel();
    owner
        .handle(Message::Request {
            client: Client::Cli,
            command: agent_core::protocol::Command::Room(request),
            authority,
            reply,
        })
        .await
        .unwrap();
    result.await.unwrap()
}

fn human(text: &str) -> RoomRequest {
    RoomRequest::Say {
        supervisor: None,
        text: text.to_owned().try_into().unwrap(),
        reply_to: None,
        request: None,
    }
}

fn poll_turn(include_context: bool) -> RoomRequest {
    RoomRequest::PollTurn {
        include_context,
        after: None,
        through: None,
    }
}

fn start_turn(first: RoomId, started: Timestamp) -> RoomRequest {
    RoomRequest::StartTurn { first, started }
}

fn post(text: &str) -> RoomRequest {
    RoomRequest::Post {
        text: text.to_owned().try_into().unwrap(),
        reply_to: None,
        request: None,
    }
}

fn supervisor(name: &str) -> Authority {
    Authority::Supervisor {
        name: name.parse().unwrap(),
    }
}

fn assigned(reply: Reply) -> agent_core::protocol::RoomTurnAssignment {
    match reply {
        Reply::RoomTurn { assignment: Some(part) } => part,
        other => panic!("expected a turn assignment, got {other:?}"),
    }
}
async fn opening(owner: &mut Owner) -> agent_core::protocol::RoomTurnAssignment {
    ask(owner, human("opening"), Authority::Owner).await.unwrap();
    assigned(ask(owner, poll_turn(false), supervisor("zeta")).await.unwrap())
}
#[tokio::test]
async fn the_supervisors_answer_in_table_order() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    assert_eq!(
        ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap(),
        Reply::RoomTurn { assignment: None }
    );
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first.clone(), Timestamp::now(&daemon.clock).unwrap()),
            supervisor("zeta"),
        )
        .await
        .unwrap(),
    );
    ask(&mut owner, carried_post("first reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
            supervisor("alpha"),
        )
        .await
        .unwrap(),
    );
    ask(
        &mut owner,
        carried_post("second reply", credential),
        supervisor("alpha"),
    )
    .await
    .unwrap();
    assert!(owner.parts.state.room_turn().is_none());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn a_named_supervisor_answers_alone() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    ask(
        &mut owner,
        RoomRequest::Say {
            supervisor: Some("alpha".parse().unwrap()),
            text: "direct".to_owned().try_into().unwrap(),
            reply_to: None,
            request: None,
        },
        Authority::Owner,
    )
    .await
    .unwrap();
    assert_eq!(
        ask(&mut owner, poll_turn(false), supervisor("zeta")).await.unwrap(),
        Reply::RoomTurn { assignment: None }
    );
    let first = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap()).first;
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
            supervisor("alpha"),
        )
        .await
        .unwrap(),
    );
    ask(&mut owner, carried_post("reply", credential), supervisor("alpha"))
        .await
        .unwrap();
    assert!(owner.parts.state.room_turn().is_none());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn the_second_supervisor_sees_the_first_reply() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
            supervisor("zeta"),
        )
        .await
        .unwrap(),
    );
    ask(&mut owner, carried_post("first reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    let part = assigned(ask(&mut owner, poll_turn(true), supervisor("alpha")).await.unwrap());
    assert_eq!(
        part.turn.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
        vec!["opening", "first reply"]
    );
    started.writer.close().unwrap();
}
#[tokio::test]
async fn a_message_during_a_turn_joins_it() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    ask(&mut owner, human("second"), Authority::Owner).await.unwrap();
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first.clone(), Timestamp::now(&daemon.clock).unwrap()),
            supervisor("zeta"),
        )
        .await
        .unwrap(),
    );
    ask(&mut owner, carried_post("reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    let part = assigned(ask(&mut owner, poll_turn(true), supervisor("alpha")).await.unwrap());
    assert_eq!(part.first, first);
    assert_eq!(
        part.turn.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
        vec!["opening", "second", "reply"]
    );
    started.writer.close().unwrap();
}
#[tokio::test]
async fn a_silent_supervisor_is_passed_after_turn_minutes() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    daemon.clock.advance(time::Duration::minutes(11));
    assigned(ask(&mut owner, poll_turn(false), supervisor("zeta")).await.unwrap());
    let at = Timestamp::now(&daemon.clock).unwrap();
    ask(&mut owner, start_turn(first, at), supervisor("zeta"))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::minutes(10));
    ask(&mut owner, RoomRequest::Read { since: None }, Authority::Owner)
        .await
        .unwrap();
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Turn);
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert!(entry.text.as_str().contains("zeta did not answer"));
    assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn repeated_start_acknowledgement_preserves_the_original_deadline() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let at = Timestamp::now(&daemon.clock).unwrap();
    ask(&mut owner, start_turn(first.clone(), at), supervisor("zeta"))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::minutes(1));
    let later = Timestamp::now(&daemon.clock).unwrap();
    ask(&mut owner, start_turn(first, later), supervisor("zeta"))
        .await
        .unwrap();
    assert_eq!(
        owner.parts.state.room_turn().unwrap().phase(),
        agent_core::decide::turn::Phase::Running { started: at }
    );
    started.writer.close().unwrap();
}
#[tokio::test]
async fn stale_start_acknowledgement_is_refused() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first.clone(), Timestamp::now(&daemon.clock).unwrap()),
            supervisor("zeta"),
        )
        .await
        .unwrap(),
    );
    ask(&mut owner, carried_post("reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    let result = ask(
        &mut owner,
        start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
        supervisor("zeta"),
    )
    .await;
    assert_eq!(result.unwrap_err().kind, FailureKind::Conflict);
    started.writer.close().unwrap();
}
#[tokio::test]
async fn another_supervisor_cannot_start_the_current_part() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let result = ask(
        &mut owner,
        start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
        supervisor("alpha"),
    )
    .await;
    assert_eq!(result.unwrap_err().kind, FailureKind::Conflict);
    started.writer.close().unwrap();
}
#[tokio::test]
async fn a_pass_records_a_turn_entry_and_advances() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let credential = carrying(
        ask(
            &mut owner,
            start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
            supervisor("zeta"),
        )
        .await
        .unwrap(),
    );
    ask(
        &mut owner,
        RoomRequest::CarriedPass {
            turn: credential,
            reason: "no comment".to_owned().try_into().unwrap(),
        },
        supervisor("zeta"),
    )
    .await
    .unwrap();
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Turn);
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert!(entry.text.as_str().contains("no comment"));
    assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn a_reloaded_turn_keeps_its_assignment() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let queued = owner.parts.store.load().await.unwrap();
    assert_eq!(queued.room_turn(), owner.parts.state.room_turn());
    ask(
        &mut owner,
        start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
        supervisor("zeta"),
    )
    .await
    .unwrap();
    let running = owner.parts.store.load().await.unwrap();
    assert_eq!(running.room_turn(), owner.parts.state.room_turn());
    assert!(running.room_turn().is_some());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn human_pollturn_and_startturn_requests_are_refused() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    assert_eq!(
        ask(&mut owner, poll_turn(false), Authority::Owner)
            .await
            .unwrap_err()
            .kind,
        FailureKind::Refused
    );
    assert_eq!(
        ask(
            &mut owner,
            start_turn("M-1".parse().unwrap(), Timestamp::now(&daemon.clock).unwrap()),
            Authority::Owner
        )
        .await
        .unwrap_err()
        .kind,
        FailureKind::Refused
    );
    started.writer.close().unwrap();
}
#[tokio::test]
async fn lightweight_polls_have_empty_preceding_and_turn_vectors() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let part = opening(&mut owner).await;
    assert_eq!(part.preceding, []);
    assert_eq!(part.turn, []);
    started.writer.close().unwrap();
}
mod completion;
mod recovery;

mod context_failure;
mod credentials;

#[path = "tests/carrier.rs"]
mod carrier;

fn carrying(reply: Reply) -> agent_core::protocol::ControlToken {
    match reply {
        Reply::RoomTurnStarted { credential } => credential,
        other => panic!("expected a carrying credential, got {other:?}"),
    }
}

fn carried_post(text: &str, turn: agent_core::protocol::ControlToken) -> RoomRequest {
    RoomRequest::CarriedPost {
        text: text.to_owned().try_into().unwrap(),
        reply_to: None,
        turn,
        request: None,
    }
}

/// Opens a turn with the human's `text` and lets both supervisors pass, so the turn ends and its entries become the
/// history that precedes the next turn.
async fn a_passed_turn(daemon: &Daemon, owner: &mut Owner, text: &str) {
    ask(owner, human(text), Authority::Owner).await.unwrap();
    for name in ["zeta", "alpha"] {
        let first = assigned(ask(owner, poll_turn(false), supervisor(name)).await.unwrap()).first;
        let credential = carrying(
            ask(
                owner,
                start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
                supervisor(name),
            )
            .await
            .unwrap(),
        );
        ask(
            owner,
            RoomRequest::CarriedPass {
                turn: credential,
                reason: "nothing to add".to_owned().try_into().unwrap(),
            },
            supervisor(name),
        )
        .await
        .unwrap();
    }
}

/// The texts of the history that precedes the turn the human opens with `text`, as the first supervisor gets it.
async fn preceding_of_a_new_turn(owner: &mut Owner, text: &str) -> (Vec<String>, Vec<String>) {
    ask(owner, human(text), Authority::Owner).await.unwrap();
    let part = assigned(ask(owner, poll_turn(true), supervisor("zeta")).await.unwrap());
    (
        part.preceding.iter().map(|e| e.text.as_str().to_owned()).collect(),
        part.turn.iter().map(|e| e.text.as_str().to_owned()).collect(),
    )
}

/// Owner 30.12: a supervisor's room history covers the last 24 hours only.
#[tokio::test]
async fn a_turn_leaves_out_room_history_older_than_a_day() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    a_passed_turn(&daemon, &mut owner, "old news").await;
    daemon.clock.advance(time::Duration::hours(25));
    let (preceding, turn) = preceding_of_a_new_turn(&mut owner, "new question").await;
    assert!(
        !preceding.iter().any(|text| text == "old news"),
        "a day-old message is not given: {preceding:?}"
    );
    assert!(
        preceding.is_empty(),
        "nothing of the day-old turn is given: {preceding:?}"
    );
    assert_eq!(turn, vec!["new question"]);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_turn_keeps_room_history_of_the_last_day() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    a_passed_turn(&daemon, &mut owner, "recent news").await;
    daemon.clock.advance(time::Duration::hours(23));
    let (preceding, turn) = preceding_of_a_new_turn(&mut owner, "new question").await;
    assert!(
        preceding.iter().any(|text| text == "recent news"),
        "a message of the last 24 hours is given: {preceding:?}"
    );
    assert_eq!(turn, vec!["new question"]);
    started.writer.close().unwrap();
}

/// Setup with an explicit `[supervision]` section and two supervisors in table order.
async fn setup_turn_test_with(supervision: &str) -> (Daemon, Owner, Sinks, Started) {
    let state = State::new();
    let daemon = Daemon::new(&state, None);
    daemon.append_config(&format!(
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\n{supervision}\n\
         [supervisors.zeta]\ncli = \"claude\"\n[supervisors.alpha]\ncli = \"claude\"\n"
    ));
    let (mut owner, sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    (daemon, owner, sinks, started)
}

#[tokio::test]
async fn the_lead_answers_first_under_lead() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test_with("agreement = \"lead\"\nlead_hours = 1").await;
    daemon.clock.advance(time::Duration::hours(1));
    ask(&mut owner, human("opening"), Authority::Owner).await.unwrap();
    let turn = owner.parts.state.room_turn().cloned().unwrap();
    assert_eq!(turn.current(), &"alpha".parse().unwrap());
    assert_eq!(turn.advance().unwrap().current(), &"zeta".parse().unwrap());
    started.writer.close().unwrap();
}

#[tokio::test]
async fn table_order_under_majority() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test_with("agreement = \"majority\"\nlead_hours = 1").await;
    daemon.clock.advance(time::Duration::hours(1));
    ask(&mut owner, human("opening"), Authority::Owner).await.unwrap();
    let turn = owner.parts.state.room_turn().cloned().unwrap();
    assert_eq!(turn.current(), &"zeta".parse().unwrap());
    assert_eq!(turn.advance().unwrap().current(), &"alpha".parse().unwrap());
    started.writer.close().unwrap();
}
