//! The `unhold` request and its reply of the control protocol: they round-trip as lines, unknown fields are refused, and
//! no supervisor may send it, whatever its permissions — only the human decides that a provider accepts an account again.

#[cfg(test)]
mod protocol_unhold {
    use agent_core::config::Permission;
    use agent_core::decide::control::{Authority, Refusal, permit_supervisor};
    use agent_core::ids::{AgentName, SupervisorName};
    use agent_core::protocol::{Client, Command, Frame, Reply, Request, RequestId, Response, UnholdRequest};

    fn name(text: &str) -> AgentName {
        text.parse().unwrap()
    }

    fn request() -> Request {
        Request::new(
            RequestId(4),
            Client::Cli,
            Command::Unhold(UnholdRequest {
                name: name("router-key"),
            }),
        )
    }

    #[test]
    fn an_unhold_request_round_trips_as_a_line_and_refuses_an_unknown_field() {
        let request = request();

        let line = request.to_line().unwrap();

        let read = Request::from_line(&line).unwrap();
        assert_eq!(read, request);
        assert_eq!(read.to_line().unwrap(), line);
        assert!(line.contains("\"command\":\"unhold\""), "{line}");
        assert!(line.contains("\"name\":\"router-key\""), "{line}");
        let with_extra = line.replacen("\"name\":", "\"extra\":true,\"name\":", 1);
        assert!(
            Request::from_line(&with_extra).is_err(),
            "an unknown field of unhold is refused: {with_extra}"
        );
    }

    #[test]
    fn the_unheld_reply_round_trips_and_writes_the_account_pause_only_when_it_ended() {
        for (account_pause_ended, written) in [(false, false), (true, true)] {
            let reply = Reply::Unheld {
                agents: vec![name("router-deep"), name("router-haiku")],
                account_pause_ended,
            };
            let frame = Frame::Response(Response::ok(RequestId(4), reply));

            let line = frame.to_line().unwrap();

            let read = Frame::from_line(&line).unwrap();
            assert_eq!(read, frame);
            assert_eq!(read.to_line().unwrap(), line);
            assert!(line.contains("\"kind\":\"unheld\""), "{line}");
            assert!(line.contains("\"agents\":[\"router-deep\",\"router-haiku\"]"), "{line}");
            assert_eq!(line.contains("account_pause_ended"), written, "{line}");
        }
    }

    #[test]
    fn no_supervisor_may_send_unhold_whatever_its_permissions() {
        let alpha: SupervisorName = "alpha".parse().unwrap();
        let every = [
            Permission::Answer,
            Permission::Stop,
            Permission::Pause,
            Permission::Unpause,
            Permission::Resume,
            Permission::Renew,
            Permission::Say,
            Permission::Remove,
            Permission::Swap,
            Permission::Add,
            Permission::Accept,
            Permission::Run,
        ];

        let decided = permit_supervisor(Authority::Supervisor { name: alpha }, &request(), &every);

        assert!(
            matches!(
                decided,
                Err(Refusal::NotPermitted {
                    command: "unhold",
                    permission: None
                })
            ),
            "{decided:?}"
        );
    }
}
