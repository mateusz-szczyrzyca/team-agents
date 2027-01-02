//! The end of a restart drain rides on the answer to a status request of protocol 15; older formats leave it out.

use super::*;
use crate::protocol::{Frame, ReplyFormat};

/// A status answer whose daemon is draining until `until`.
fn frame_draining() -> Frame {
    let mut response = Response::ok(RequestId(11), Reply::Teams { teams: vec![] });
    response.drain_until = Some("2026-12-24T12:02:00Z".parse().unwrap());
    Frame::Response(response)
}

#[test]
fn a_status_answer_carries_drain_until_from_protocol_fifteen() {
    let frame = frame_draining();

    let line = frame.to_line_for(ReplyFormat::Drain).unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value.pointer("/protocol"), Some(&serde_json::Value::from(15)), "{line}");
    assert_eq!(
        value.pointer("/drain_until"),
        Some(&serde_json::Value::from("2026-12-24T12:02:00Z")),
        "{line}"
    );

    let (read, format) = Frame::from_line_negotiated_with_format(&line).unwrap();
    assert_eq!(format, ReplyFormat::Drain);
    assert_eq!(read, frame);
}

#[test]
fn clients_below_protocol_fifteen_get_no_drain_until() {
    let frame = frame_draining();

    for format in [ReplyFormat::Legacy, ReplyFormat::Resources] {
        let line = frame.to_line_for(format).unwrap();

        assert!(!line.contains("drain_until"), "{format:?}: {line}");
        let Frame::Response(read) = Frame::from_line_negotiated(&line).unwrap() else {
            panic!("the line is an answer");
        };
        assert_eq!(read.drain_until, None, "{format:?}");
    }
}
