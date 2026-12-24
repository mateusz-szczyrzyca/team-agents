//! The state of the shared devices rides on the answer to a status request of protocol 14; the older formats leave it out.

use super::*;
use crate::protocol::{Frame, ReplyFormat};

/// A status answer with one held device and one device missing at start.
fn frame_with_resources() -> Frame {
    let mut response = Response::ok(RequestId(11), Reply::Teams { teams: vec![] });
    response.resources = vec![
        ResourceStatus {
            name: CheckName::try_from(String::from("rp2350")).unwrap(),
            holder: Some(ResourceHolder {
                task: "task-20261224-120000-0000".parse().unwrap(),
                what: String::from("flash the board"),
                since: "2026-12-24T12:00:00Z".parse().unwrap(),
            }),
            waiting: 2,
            missing: None,
        },
        ResourceStatus {
            name: CheckName::try_from(String::from("scope")).unwrap(),
            holder: None,
            waiting: 0,
            missing: Some(String::from("/dev/ttyACM1")),
        },
    ];
    Frame::Response(response)
}

#[test]
fn a_status_answer_carries_the_resources_from_protocol_fourteen() {
    let frame = frame_with_resources();

    let line = frame.to_line_for(ReplyFormat::Resources).unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value.pointer("/protocol"), Some(&serde_json::Value::from(14)), "{line}");
    assert_eq!(
        value.pointer("/resources/0/holder/task"),
        Some(&serde_json::Value::from("task-20261224-120000-0000")),
        "{line}"
    );

    let (read, format) = Frame::from_line_negotiated_with_format(&line).unwrap();
    assert_eq!(format, ReplyFormat::Resources);
    assert_eq!(read, frame);
}

#[test]
fn a_client_of_protocol_thirteen_gets_no_resources() {
    let frame = frame_with_resources();

    let line = frame.to_line_for(ReplyFormat::IdleCause).unwrap();

    assert!(!line.contains("resources"), "{line}");
    let Frame::Response(read) = Frame::from_line_negotiated(&line).unwrap() else {
        panic!("the line is an answer");
    };
    assert_eq!(read.resources, Vec::new());
}

#[test]
fn a_daemon_of_protocol_thirteen_reads_no_resources() {
    let line =
        r#"{"type":"response","protocol":13,"id":3,"result":{"status":"ok","reply":{"kind":"teams","teams":[]}}}"#;

    let Frame::Response(response) = Frame::from_line_negotiated(line).unwrap() else {
        panic!("the line is an answer");
    };

    assert_eq!(response.resources, Vec::new());
}
