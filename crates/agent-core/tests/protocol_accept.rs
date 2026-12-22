//! The `accept` request and its reply of the control protocol: they round-trip as lines, and unknown fields are refused.

#[cfg(test)]
mod protocol_accept {
    use agent_core::ids::TeamId;
    use agent_core::protocol::{AcceptRequest, Client, Command, Frame, Reply, Request, RequestId, Response};

    fn team() -> TeamId {
        "team-20261111-153001-t5m8".parse().unwrap()
    }

    #[test]
    fn an_accept_request_and_its_reply_round_trip_as_lines() {
        let request = Request::new(
            RequestId(9),
            Client::Cli,
            Command::Accept(AcceptRequest { team: team() }),
        );
        let line = request.to_line().unwrap();
        let read = Request::from_line(&line).unwrap();
        assert_eq!(read, request);
        assert_eq!(read.to_line().unwrap(), line);
        assert!(line.contains("\"command\":\"accept\""), "{line}");
        let with_extra = line.replacen("\"team\":", "\"extra\":true,\"team\":", 1);
        assert!(
            Request::from_line(&with_extra).is_err(),
            "an unknown field of accept is refused: {with_extra}"
        );

        let frame = Frame::Response(Response::ok(RequestId(9), Reply::Accepted { team: team() }));
        let line = frame.to_line().unwrap();
        let read = Frame::from_line(&line).unwrap();
        assert_eq!(read, frame);
        assert_eq!(read.to_line().unwrap(), line);
        assert!(line.contains("\"kind\":\"accepted\""), "{line}");
    }
}
