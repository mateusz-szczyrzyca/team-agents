//! CLI boundaries and output for the shared supervisors' room.
use super::*;
use crate::fixtures::at;
use crate::testing::{Answer, FakeDaemon};
use agent_core::protocol::{Command as Request, Frame, Reply, Response, RoomRequest};
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind, RoomText};

fn entry(id: &str, from: RoomAuthor, kind: RoomKind, text: &str) -> RoomEntry {
    RoomEntry {
        id: id.parse().unwrap(),
        at: at(1),
        from,
        kind,
        text: text.to_owned().try_into().unwrap(),
        to: None,
        reply_to: None,
    }
}
fn line(request: &agent_core::protocol::Request, reply: Reply) -> Answer {
    Answer::Lines(vec![
        Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
    ])
}
async fn execute(dir: &tempfile::TempDir, args: &[&str]) -> (Result<(), CommandError>, String) {
    let Invocation::Steer(steer) = parse_invocation(std::iter::once("agent").chain(args.iter().copied())).unwrap()
    else {
        panic!("expected a steering command")
    };
    let environment = Environment::new(Some(dir.path().as_os_str().to_owned()));
    let mut out = Vec::new();
    let result = execute_steer(&environment, steer, &mut out).await;
    (result, String::from_utf8(out).unwrap())
}
fn text(value: &str) -> RoomText {
    value.to_owned().try_into().unwrap()
}

#[tokio::test]
async fn agent_room_prints_since_an_entry() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        assert_eq!(
            request.command,
            Request::Room(RoomRequest::Read {
                since: Some("M-9".parse().unwrap())
            })
        );
        line(
            request,
            Reply::Room {
                entries: vec![entry(
                    "M-10",
                    RoomAuthor::Supervisor("alpha".parse().unwrap()),
                    RoomKind::Action,
                    "**quoted** <script>",
                )],
                more: false,
            },
        )
    });
    let (result, out) = execute(&dir, &["room", "--since", "M-9"]).await;
    assert!(matches!(result, Ok(())), "{result:?}");
    assert_eq!(
        out,
        format!("M-10 {} supervisor:alpha action\n**quoted** <script>\n", at(1))
    );
    assert_eq!(daemon.requests().len(), 1);
}

#[tokio::test]
async fn room_commands_send_validated_human_and_supervisor_requests() {
    let cases = [
        (
            vec!["say", "--to-supervisor", "世界"],
            RoomRequest::Say {
                supervisor: None,
                text: text("世界"),
                request: None,
            },
        ),
        (
            vec!["say", "--to-supervisor", "alpha", "hello"],
            RoomRequest::Say {
                supervisor: Some("alpha".parse().unwrap()),
                text: text("hello"),
                request: None,
            },
        ),
        (
            vec!["room", "pass", "nothing to add"],
            RoomRequest::Pass {
                reason: text("nothing to add"),
            },
        ),
    ];
    for (args, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
            line(
                request,
                Reply::Applied {
                    tasks: vec![],
                    entry: None,
                },
            )
        });
        let (result, out) = execute(&dir, &args).await;
        assert!(matches!(result, Ok(())), "{args:?}: {result:?}");
        assert_eq!(out, "");
        assert_eq!(
            daemon
                .requests()
                .into_iter()
                .map(|request| request.command)
                .collect::<Vec<_>>(),
            vec![Request::Room(expected)]
        );
    }
    for (args, expected_text, expected_reply_to) in [
        (
            vec!["room", "post", "reply", "--reply-to", "M-9"],
            text("reply"),
            Some("M-9".parse().unwrap()),
        ),
        (vec!["room", "post", "reply"], text("reply"), None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
            line(
                request,
                Reply::Applied {
                    tasks: vec![],
                    entry: None,
                },
            )
        });
        let (result, out) = execute(&dir, &args).await;
        assert!(matches!(result, Ok(())), "{args:?}: {result:?}");
        assert_eq!(out, "");
        assert_eq!(daemon.requests().len(), 1, "{args:?}: one request");
        let sent = daemon.requests().into_iter().next().unwrap().command;
        let Request::Room(RoomRequest::Post {
            text: sent_text,
            reply_to,
            request,
        }) = sent
        else {
            panic!("{args:?}: a room post, not {sent:?}");
        };
        assert_eq!(sent_text, expected_text, "{args:?}");
        assert_eq!(reply_to, expected_reply_to, "{args:?}");
        let request = request.expect("a room post carries a request id");
        assert_eq!(
            request.as_str().parse::<agent_core::ids::RoomRequestId>().unwrap(),
            request,
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn room_text_is_bounded_before_connecting_for_every_write() {
    let too_large = "é".repeat(8192) + "x";
    for args in [
        vec!["say", "--to-supervisor", too_large.as_str()],
        vec!["room", "post", too_large.as_str()],
        vec!["room", "pass", too_large.as_str()],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (result, out) = execute(&dir, &args).await;
        assert!(
            matches!(
                result,
                Err(CommandError::RoomInput(commands::room::RoomInputError::Text(
                    agent_core::state::InvalidRoomText
                )))
            ),
            "{result:?}"
        );
        assert_eq!(out, "");
    }
}

#[tokio::test]
async fn room_accepts_the_exact_unicode_text_limit() {
    let full = "é".repeat(8192);
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        line(
            request,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        )
    });
    let (result, _) = execute(&dir, &["room", "post", &full]).await;
    assert!(matches!(result, Ok(())), "{result:?}");
    assert_eq!(daemon.requests().len(), 1, "one room post request");
    let sent = daemon.requests().into_iter().next().unwrap().command;
    let Request::Room(RoomRequest::Post {
        text: sent_text,
        reply_to,
        request,
    }) = sent
    else {
        panic!("a room post, not {sent:?}");
    };
    assert_eq!(sent_text, text(&full));
    assert_eq!(reply_to, None);
    let request = request.expect("a room post carries a request id");
    assert_eq!(
        request.as_str().parse::<agent_core::ids::RoomRequestId>().unwrap(),
        request
    );
}

#[tokio::test(start_paused = true)]
async fn room_follow_advances_its_cursor_and_propagates_disconnection() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| match &request.command {
        Request::Room(RoomRequest::Read { since: None }) => line(
            request,
            Reply::Room {
                entries: vec![entry(
                    "M-1",
                    RoomAuthor::Human {
                        login: Some("owner@example.com".parse().unwrap()),
                    },
                    RoomKind::Message,
                    "one",
                )],
                more: false,
            },
        ),
        Request::Room(RoomRequest::Read { since: Some(id) }) if id.to_string() == "M-1" => line(
            request,
            Reply::Room {
                entries: vec![entry("M-2", RoomAuthor::Daemon, RoomKind::Turn, "two")],
                more: false,
            },
        ),
        Request::Room(RoomRequest::Read { since: Some(id) }) if id.to_string() == "M-2" => Answer::Close,
        other => panic!("unexpected request {other:?}"),
    });
    let (result, out) = execute(&dir, &["room", "--follow"]).await;
    assert!(
        matches!(
            result,
            Err(CommandError::Control(ControlError::Client(ClientError::Closed)))
        ),
        "{result:?}"
    );
    assert_eq!(
        out,
        format!(
            "M-1 {} human:owner@example.com message\none\nM-2 {} daemon turn\ntwo\n",
            at(1),
            at(1)
        )
    );
    assert_eq!(daemon.requests().len(), 3);
}

#[tokio::test]
async fn room_reads_every_page_without_follow_and_prints_an_empty_room() {
    for empty in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), move |request| match &request.command {
            Request::Room(RoomRequest::Read { since: None }) if !empty => line(
                request,
                Reply::Room {
                    entries: vec![entry(
                        "M-1",
                        RoomAuthor::Human { login: None },
                        RoomKind::Message,
                        "one",
                    )],
                    more: true,
                },
            ),
            Request::Room(RoomRequest::Read { .. }) => line(
                request,
                Reply::Room {
                    entries: vec![],
                    more: false,
                },
            ),
            other => panic!("unexpected request {other:?}"),
        });
        let (result, out) = execute(&dir, &["room"]).await;
        assert!(matches!(result, Ok(())), "{result:?}");
        assert_eq!(
            out,
            if empty {
                String::new()
            } else {
                format!("M-1 {} human message\none\n", at(1))
            }
        );
        assert_eq!(daemon.requests().len(), if empty { 1 } else { 2 });
    }
}

#[test]
fn room_parser_refuses_mixed_read_write_options_and_invalid_ids() {
    for args in [
        vec!["room", "--follow", "post", "text"],
        vec!["room", "--since", "M-1", "pass", "reason"],
        vec!["room", "--since", "M-0"],
        vec!["room", "post", "text", "--reply-to", "M-0"],
        vec!["say", "--to-supervisor"],
        vec!["say"],
        vec!["room", "pass"],
    ] {
        let error = parse_invocation(std::iter::once("agent").chain(args)).unwrap_err();
        assert!(matches!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict
                | clap::error::ErrorKind::ValueValidation
                | clap::error::ErrorKind::MissingRequiredArgument
                | clap::error::ErrorKind::InvalidValue
        ));
    }
}

#[test]
fn human_room_input_reports_invalid_names_and_argument_counts() {
    assert!(matches!(
        commands::room::human(&["bad name".to_owned(), "text".to_owned()]),
        Err(commands::room::RoomInputError::Name(_))
    ));
    for parts in [vec![], vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]] {
        assert!(matches!(
            commands::room::human(&parts),
            Err(commands::room::RoomInputError::Syntax)
        ));
    }
}

#[tokio::test]
async fn room_propagates_output_and_unexpected_reply_errors() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        line(
            request,
            Reply::Room {
                entries: vec![],
                more: false,
            },
        )
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let result = commands::room::run(
        &mut connection,
        RoomRequest::Read { since: None },
        commands::room::ReadMode::Once,
        &mut Broken,
    )
    .await;
    assert!(matches!(result, Err(ControlError::Output(error)) if error.kind() == std::io::ErrorKind::BrokenPipe));
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        line(
            request,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        )
    });
    let (result, out) = execute(&dir, &["room"]).await;
    assert!(matches!(
        result,
        Err(CommandError::Control(ControlError::UnexpectedReply { kind: "applied" }))
    ));
    assert_eq!(out, "");
    assert_eq!(daemon.requests().len(), 1);
}

#[tokio::test]
async fn agent_room_post_sends_a_fresh_request_id_each_call() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        line(
            request,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        )
    });
    for _ in 0..2 {
        let (result, out) = execute(&dir, &["room", "post", "reply"]).await;
        assert!(matches!(result, Ok(())), "{result:?}");
        assert_eq!(out, "");
    }
    let sent = daemon.requests();
    let mut ids = Vec::new();
    for request in &sent {
        let Request::Room(RoomRequest::Post {
            text: sent_text,
            reply_to,
            request: id,
        }) = &request.command
        else {
            panic!("a room post: {:?}", request.command);
        };
        assert_eq!(sent_text.as_str(), "reply");
        assert_eq!(*reply_to, None);
        let id = id.clone().expect("the post carries a request id");
        assert_eq!(id.as_str().parse::<agent_core::ids::RoomRequestId>().unwrap(), id);
        ids.push(id);
    }
    let [first, second] = ids.as_slice() else {
        panic!("two posts send two request ids: {ids:?}");
    };
    assert_ne!(first, second, "two calls send two different ids");
}

#[tokio::test]
async fn agent_room_post_reuses_the_given_request_id() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        line(
            request,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        )
    });
    let (result, out) = execute(&dir, &["room", "post", "reply", "--request", "try-1"]).await;
    assert!(matches!(result, Ok(())), "{result:?}");
    assert_eq!(out, "");
    assert_eq!(
        daemon.requests().into_iter().map(|r| r.command).collect::<Vec<_>>(),
        vec![Request::Room(RoomRequest::Post {
            text: text("reply"),
            reply_to: None,
            request: Some("try-1".parse::<agent_core::ids::RoomRequestId>().unwrap()),
        })],
    );
}

#[tokio::test(start_paused = true)]
async fn agent_room_post_that_times_out_is_not_failed() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |_request| Answer::Silence);
    let (result, out) = execute(&dir, &["room", "post", "ready for review", "--request", "retry-me-1"]).await;
    assert_eq!(out, "");
    let error = result.expect_err("the answer did not come within the deadline");
    let mut err = Vec::new();
    let code = crate::finish(Err(error), &mut err).unwrap();
    assert_eq!(
        code,
        ExitCode::from(crate::commands::room::RoomError::REFUSED_TEMPORARY)
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "agent: Not confirmed yet: the daemon is busy and may still write it. Check the room before you send it again; sending it again cannot write it twice. (retry-me-1)\n"
    );
    drop(daemon);
}
