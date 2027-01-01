//! Room commands use the owner's state and real history without starting any models.
use super::*;
use crate::daemon::owner::{
    Authority, Message,
    fixture::{Daemon, Sinks},
};
use agent_core::{
    history::MaxTextBytes,
    state::{RoomAuthor, RoomEntry, RoomKind, State},
};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, Started, TracingReporter};
use std::sync::Arc;

async fn setup(configured: bool) -> (Daemon, Owner, Sinks, Started) {
    let daemon = Daemon::new(&State::new(), None);
    if configured {
        daemon.append_config(
            "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\n",
        );
    }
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
fn post(text: &str) -> RoomRequest {
    RoomRequest::Post {
        text: text.to_owned().try_into().unwrap(),
        reply_to: None,
        request: None,
    }
}
fn supervisor() -> Authority {
    Authority::Supervisor {
        name: "alpha".parse().unwrap(),
    }
}

#[tokio::test]
async fn the_human_says_to_the_supervisors() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    let result = ask(&mut owner, human("hello 世界"), Authority::Owner).await;
    assert_eq!(
        result,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    let entry = owner.parts.state.room().first().unwrap();
    assert_eq!(
        (
            entry.id.to_string(),
            entry.from.clone(),
            entry.kind,
            entry.text.as_str(),
            entry.to.clone()
        ),
        (
            "M-1".into(),
            RoomAuthor::Human { login: None },
            RoomKind::Message,
            "hello 世界",
            None
        )
    );
    assert_eq!(owner.parts.store.load().await.unwrap(), owner.parts.state);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn named_human_messages_validate_the_recipient_and_keep_the_web_login() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    let unknown = RoomRequest::Say {
        supervisor: Some("missing".parse().unwrap()),
        text: "hello".to_owned().try_into().unwrap(),
        reply_to: None,
        request: None,
    };
    assert_eq!(
        ask(&mut owner, unknown, Authority::Owner).await,
        Err(Failure {
            kind: FailureKind::Refused,
            message: "unknown supervisor missing; configured supervisors: alpha".into(),
        })
    );
    let result = owner
        .room_request(
            &Client::Dashboard {
                login: "owner@example.com".parse().unwrap(),
            },
            RoomRequest::Say {
                supervisor: Some("alpha".parse().unwrap()),
                text: "directed".to_owned().try_into().unwrap(),
                reply_to: None,
                request: None,
            },
            DecidedBy::Human,
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    let entry = owner.parts.state.room().first().unwrap();
    assert_eq!(entry.to.as_ref().unwrap().supervisor().as_str(), "alpha");
    assert_eq!(
        entry.from,
        RoomAuthor::Human {
            login: Some("owner@example.com".parse().unwrap())
        }
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_post_outside_a_turn_wakes_no_one() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    let before = owner.parts.state.clone();
    let request = RoomRequest::Post {
        text: "reply".to_owned().try_into().unwrap(),
        reply_to: Some("M-1".parse().unwrap()),
        request: None,
    };
    assert_eq!(
        ask(&mut owner, request, supervisor()).await,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    let entry = owner.parts.state.room().first().unwrap().clone();
    assert_eq!(entry.from, RoomAuthor::Supervisor("alpha".parse().unwrap()));
    assert_eq!(entry.reply_to, Some("M-1".parse().unwrap()));
    let mut expected = before;
    expected.record_room(entry, std::num::NonZeroUsize::new(200).unwrap());
    assert_eq!(owner.parts.state, expected);
    assert!(owner.runs.is_empty());
    assert!(owner.outbox.is_empty());
    started.writer.close().unwrap();
}

#[tokio::test]
async fn the_seventh_post_in_an_hour_is_refused() {
    let (daemon, mut owner, _sinks, started) = setup(true).await;
    for _ in 0..6 {
        assert_eq!(
            ask(&mut owner, post("reply"), supervisor()).await,
            Ok(Reply::Applied {
                tasks: vec![],
                entry: None,
            })
        );
        daemon.clock.advance(time::Duration::minutes(1));
    }
    let before = owner.parts.state.clone();
    assert_eq!(
        ask(&mut owner, post("refused"), supervisor()).await,
        Err(Failure {
            kind: FailureKind::Refused,
            message: "room posting limit reached; wait 54 minutes".into(),
        })
    );
    assert_eq!(owner.parts.state, before);
    daemon.clock.advance(time::Duration::minutes(54));
    assert_eq!(
        ask(&mut owner, post("allowed"), supervisor()).await,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn room_reads_page_entries_after_a_numeric_cursor_for_both_roles() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    for _ in 0..102 {
        assert_eq!(
            ask(&mut owner, human("entry"), Authority::Owner).await,
            Ok(Reply::Applied {
                tasks: vec![],
                entry: None,
            })
        );
    }
    let expected = owner.parts.state.room().to_vec();
    assert_eq!(
        ask(&mut owner, RoomRequest::Read { since: None }, Authority::Owner).await,
        Ok(Reply::Room {
            entries: expected[..100].to_vec(),
            more: true
        })
    );
    assert_eq!(
        ask(
            &mut owner,
            RoomRequest::Read {
                since: Some("M-100".parse().unwrap())
            },
            supervisor()
        )
        .await,
        Ok(Reply::Room {
            entries: expected[100..].to_vec(),
            more: false
        })
    );
    assert_eq!(
        ask(
            &mut owner,
            RoomRequest::Read {
                since: Some("M-102".parse().unwrap())
            },
            supervisor()
        )
        .await,
        Ok(Reply::Room {
            entries: vec![],
            more: false
        })
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn room_is_unavailable_without_supervisors_and_humans_cannot_post_or_pass() {
    for configured in [false, true] {
        let (_daemon, mut owner, _sinks, started) = setup(configured).await;
        let requests = if configured {
            vec![
                post("forged"),
                RoomRequest::Pass {
                    reason: "pass".to_owned().try_into().unwrap(),
                },
            ]
        } else {
            vec![human("hello"), RoomRequest::Read { since: None }]
        };
        for request in requests {
            let refusal = ask(&mut owner, request, Authority::Owner).await.unwrap_err();
            assert_eq!(refusal.kind, FailureKind::Refused);
        }
        assert_eq!(owner.parts.state.room(), &[]);
        started.writer.close().unwrap();
    }
}

#[tokio::test]
async fn pass_refuses_without_an_open_turn_and_exhausted_ids_refuse_writes() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    assert_eq!(
        ask(
            &mut owner,
            RoomRequest::Pass {
                reason: "nothing to add".to_owned().try_into().unwrap()
            },
            supervisor()
        )
        .await,
        Err(Failure {
            kind: FailureKind::Refused,
            message: "no turn is open".into()
        })
    );
    owner.parts.state.record_room(
        RoomEntry {
            id: "M-18446744073709551615".parse().unwrap(),
            at: crate::fixtures::at(0),
            from: RoomAuthor::Daemon,
            kind: RoomKind::Turn,
            text: "last".to_owned().try_into().unwrap(),
            to: None,
            reply_to: None,
        },
        std::num::NonZeroUsize::new(200).unwrap(),
    );
    let before = owner.parts.state.clone();
    assert_eq!(
        ask(&mut owner, human("overflow"), Authority::Owner).await,
        Err(Failure {
            kind: FailureKind::Refused,
            message: "room identifiers are exhausted".into()
        })
    );
    assert_eq!(owner.parts.state, before);
    started.writer.close().unwrap();
}

async fn validation_request(owner: &mut Owner, request: RoomRequest, authority: Authority) -> Result<Reply, Failure> {
    let (reply, result) = tokio::sync::oneshot::channel();
    let handled = owner
        .handle(Message::Request {
            client: Client::Cli,
            command: agent_core::protocol::Command::Room(request),
            authority,
            reply,
        })
        .await;
    assert!(matches!(handled, Ok(())), "request terminated the owner: {handled:?}");
    result.await.unwrap()
}

#[tokio::test]
async fn room_validation_refuses_redaction_expansion_and_keeps_serving_requests() {
    for (secret, text) in [("x", "x".repeat(16_384)), ("ab", "ab".repeat(8_000))] {
        for (request, authority) in [(human(&text), Authority::Owner), (post(&text), supervisor())] {
            let (daemon, mut owner, _sinks, started) = setup(true).await;
            started.writer.close().unwrap();
            let started = History::start_with_secrets(
                HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
                Setup {
                    reporter: Arc::new(TracingReporter),
                    capacity: DEFAULT_QUEUE,
                },
                agent_core::config::Secrets::parse(&format!("github_token = '{secret}'"), 0o600).unwrap(),
            )
            .unwrap();
            owner.history = started.history.clone();
            let before = owner.parts.state.clone();
            assert_eq!(
                validation_request(&mut owner, request, authority).await,
                Err(Failure {
                    kind: FailureKind::Refused,
                    message: "redacted room text exceeds 16 KiB or identity contains a credential".into(),
                })
            );
            assert_eq!(owner.parts.state, before);
            assert!(owner.room_posts.values().all(Vec::is_empty));
            assert_eq!(
                agent_runtime::history::Reader::open(&daemon.home.history_file())
                    .unwrap()
                    .daemon_logs()
                    .unwrap(),
                []
            );
            assert_eq!(
                validation_request(&mut owner, human("hello"), Authority::Owner).await,
                Ok(Reply::Applied {
                    tasks: vec![],
                    entry: None,
                })
            );
            assert_eq!(owner.parts.state.room().len(), 1);
            started.writer.close().unwrap();
        }
    }
}

#[tokio::test]
async fn room_validation_refuses_secret_identities_and_keeps_serving_requests() {
    for (request, authority) in [
        (
            RoomRequest::Say {
                supervisor: Some("alpha".parse().unwrap()),
                text: "hello".to_owned().try_into().unwrap(),
                reply_to: None,
                request: None,
            },
            Authority::Owner,
        ),
        (post("hello"), supervisor()),
    ] {
        let (daemon, mut owner, _sinks, started) = setup(true).await;
        started.writer.close().unwrap();
        let started = History::start_with_secrets(
            HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: DEFAULT_QUEUE,
            },
            agent_core::config::Secrets::parse("github_token = 'alpha'", 0o600).unwrap(),
        )
        .unwrap();
        owner.history = started.history.clone();
        let before = owner.parts.state.clone();
        assert_eq!(
            validation_request(&mut owner, request, authority).await,
            Err(Failure {
                kind: FailureKind::Refused,
                message: "redacted room text exceeds 16 KiB or identity contains a credential".into(),
            })
        );
        assert_eq!(owner.parts.state, before);
        assert!(owner.room_posts.values().all(Vec::is_empty));
        assert_eq!(
            agent_runtime::history::Reader::open(&daemon.home.history_file())
                .unwrap()
                .daemon_logs()
                .unwrap(),
            []
        );
        assert_eq!(
            validation_request(&mut owner, human("hello"), Authority::Owner).await,
            Ok(Reply::Applied {
                tasks: vec![],
                entry: None,
            })
        );
        assert_eq!(owner.parts.state.room().len(), 1);
        started.writer.close().unwrap();
    }
}

/// An owner host action is retained and acknowledged with `Applied`, the reply of every room write: the host
/// helper's room audit reads that reply as retained (the status dedup of #1313 counts on it).
#[tokio::test]
async fn an_owner_host_action_is_retained_and_acknowledged_as_applied() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    let action = RoomRequest::HostAction {
        supervisor: "alpha".parse().unwrap(),
        verb: agent_core::hostctl::HostVerb::Status,
        mode: None,
        outcome: agent_core::hostctl::HostOutcome::Refused,
        detail: Some("refused: a rebuild request is running".to_owned().try_into().unwrap()),
    };
    assert_eq!(
        ask(&mut owner, action, Authority::Owner).await,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(
        (entry.from.clone(), entry.kind, entry.text.as_str()),
        (
            RoomAuthor::Daemon,
            RoomKind::Action,
            "supervisor:alpha hostctl status daemon: refused: refused: a rebuild request is running"
        )
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_say_with_an_unknown_reply_to_is_refused() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    let unknown_reply = RoomRequest::Say {
        supervisor: Some("alpha".parse().unwrap()),
        text: "a) First".to_owned().try_into().unwrap(),
        reply_to: Some("M-99".parse().unwrap()),
        request: None,
    };
    let result = ask(&mut owner, unknown_reply, Authority::Owner).await;
    let Err(failure) = result else {
        panic!("expected refusal for unknown reply_to, got {result:?}");
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(
        failure.message.contains("M-99"),
        "refusal message must name the unknown room id: {}",
        failure.message
    );
    assert!(owner.parts.state.room().is_empty());
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_say_with_reply_to_keeps_it_on_the_entry() {
    let (_daemon, mut owner, _sinks, started) = setup(true).await;
    assert_eq!(
        ask(&mut owner, post("Choose one:\na) First\nb) Second"), supervisor()).await,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    let target: RoomId = "M-1".parse().unwrap();
    let reply = RoomRequest::Say {
        supervisor: Some("alpha".parse().unwrap()),
        text: "b) Second".to_owned().try_into().unwrap(),
        reply_to: Some(target.clone()),
        request: None,
    };
    assert_eq!(
        ask(&mut owner, reply, Authority::Owner).await,
        Ok(Reply::Applied {
            tasks: vec![],
            entry: None,
        })
    );
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.reply_to, Some(target));
    assert_eq!(entry.to.as_ref().unwrap().supervisor().as_str(), "alpha");
    assert_eq!(entry.text.as_str(), "b) Second");
    started.writer.close().unwrap();
}
