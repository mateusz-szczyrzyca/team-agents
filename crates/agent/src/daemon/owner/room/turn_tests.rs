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
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.zeta]\ncli = \"claude\"\n[supervisors.alpha]\ncli = \"claude\"\n",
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
    }
}

fn poll_turn(include_context: bool) -> RoomRequest {
    RoomRequest::PollTurn { include_context }
}

fn start_turn(first: RoomId, started: Timestamp) -> RoomRequest {
    RoomRequest::StartTurn { first, started }
}

fn post(text: &str) -> RoomRequest {
    RoomRequest::Post {
        text: text.to_owned().try_into().unwrap(),
        reply_to: None,
    }
}

fn supervisor(name: &str) -> Authority {
    Authority::Supervisor {
        name: name.parse().unwrap(),
    }
}

#[tokio::test]
async fn the_supervisors_answer_in_table_order() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Send a human message
    assert_eq!(
        ask(&mut owner, human("hello"), Authority::Owner).await,
        Ok(Reply::Applied { tasks: vec![] })
    );

    // zeta should get assignment first
    let zeta_poll = ask(&mut owner, poll_turn(false), supervisor("zeta")).await;
    // Expect Some assignment only to zeta
    // This should fail since the stub returns None
    todo!("Implement proper assignment logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_named_supervisor_answers_alone() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Send message to alpha specifically
    let request = RoomRequest::Say {
        supervisor: Some("alpha".parse().unwrap()),
        text: "direct message".to_owned().try_into().unwrap(),
    };
    assert_eq!(
        ask(&mut owner, request, Authority::Owner).await,
        Ok(Reply::Applied { tasks: vec![] })
    );

    // Only alpha should receive an assignment
    let alpha_poll = ask(&mut owner, poll_turn(false), supervisor("alpha")).await;
    // Should get assignment, but currently returns None due to stub
    todo!("Implement proper assignment logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn the_second_supervisor_sees_the_first_reply() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // zeta posts a reply
    assert_eq!(
        ask(&mut owner, post("first reply"), supervisor("zeta")).await,
        Ok(Reply::Applied { tasks: vec![] })
    );

    // alpha's poll should include both initiating text and reply
    let alpha_poll = ask(&mut owner, poll_turn(true), supervisor("alpha")).await;
    // Check that turn entries include both initiating text and reply
    todo!("Implement proper context inclusion logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_message_during_a_turn_joins_it() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Send two human messages
    assert_eq!(
        ask(&mut owner, human("first"), Authority::Owner).await,
        Ok(Reply::Applied { tasks: vec![] })
    );
    assert_eq!(
        ask(&mut owner, human("second"), Authority::Owner).await,
        Ok(Reply::Applied { tasks: vec![] })
    );

    // Check that the same turn first ID and both messages are in the next supervisor's context
    let alpha_poll = ask(&mut owner, poll_turn(true), supervisor("alpha")).await;
    todo!("Verify turn ID consistency and message inclusion");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_silent_supervisor_is_passed_after_turn_minutes() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Poll zeta to get assignment
    let zeta_poll = ask(&mut owner, poll_turn(false), supervisor("zeta")).await;
    // Advance clock beyond default ten minutes
    daemon.clock.advance(time::Duration::minutes(11));

    // Confirm queued parts never expire
    // Acknowledge actual current Timestamp
    // Advance ten minutes, issue Read and confirm the daemon's turn entry says zeta did not answer and alpha is next
    todo!("Implement turn timeout logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn repeated_start_acknowledgement_preserves_the_original_deadline() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Acknowledge once
    // Advance a minute
    daemon.clock.advance(time::Duration::minutes(1));
    // Acknowledge again
    // Assert persisted turn phase retains its first start time
    todo!("Implement start acknowledgment preservation logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn stale_start_acknowledgement_is_refused() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Complete zeta's post
    assert_eq!(
        ask(&mut owner, post("reply"), supervisor("zeta")).await,
        Ok(Reply::Applied { tasks: vec![] })
    );

    // Acknowledge zeta's old first ID and expect FailureKind::Conflict
    let old_id: RoomId = "M-1".parse().unwrap();
    let timestamp = crate::fixtures::at(0);
    let start_request = start_turn(old_id, timestamp);
    let result = ask(&mut owner, start_request, supervisor("zeta")).await;
    // Should expect refusal with Conflict
    todo!("Implement stale acknowledgment refusal logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn another_supervisor_cannot_start_the_current_part() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Acknowledge as alpha while zeta is current
    // Expect refusal or conflict
    let current_id: RoomId = "M-1".parse().unwrap();
    let timestamp = crate::fixtures::at(0);
    let start_request = start_turn(current_id, timestamp);
    let result = ask(&mut owner, start_request, supervisor("alpha")).await;
    // Should be refused since alpha is not current
    todo!("Implement current supervisor validation logic");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_pass_records_a_turn_entry_and_advances() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Pass as zeta
    let pass_request = RoomRequest::Pass {
        reason: "no comment".to_owned().try_into().unwrap(),
    };
    assert_eq!(
        ask(&mut owner, pass_request, supervisor("zeta")).await,
        Ok(Reply::Applied { tasks: vec![] })
    );

    // Check RoomKind::Turn and RoomAuthor::Daemon and alpha's assignment
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Turn);
    assert_eq!(entry.from, RoomAuthor::Daemon);

    // Alpha should get assignment
    let alpha_poll = ask(&mut owner, poll_turn(false), supervisor("alpha")).await;
    todo!("Verify alpha gets assignment after pass");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_reloaded_turn_keeps_its_assignment() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Check that stored State reload has the queued or running turn unchanged
    let state_before = owner.parts.state.clone();

    // TODO: Simulate state reload and verify turn assignment persistence
    todo!("Implement state reload and assignment persistence check");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn human_pollturn_and_startturn_requests_are_refused() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Human PollTurn and StartTurn requests must be refused
    let poll_result = ask(&mut owner, poll_turn(false), Authority::Owner).await;
    assert_eq!(poll_result.err().unwrap().kind, FailureKind::Refused);

    let start_result = ask(
        &mut owner,
        start_turn("M-1".parse().unwrap(), crate::fixtures::at(0)),
        Authority::Owner,
    )
    .await;
    assert_eq!(start_result.err().unwrap().kind, FailureKind::Refused);

    started.writer.close().unwrap();
}

#[tokio::test]
async fn lightweight_polls_have_empty_preceding_and_turn_vectors() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;

    // Lightweight polls should have empty preceding and turn vectors
    let poll_result = ask(&mut owner, poll_turn(false), supervisor("zeta")).await;
    // Currently returns None due to stub
    todo!("Verify empty vectors in lightweight polls");

    started.writer.close().unwrap();
}
