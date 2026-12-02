//! Compatibility of the resume reply with strict older clients.
use super::*;

fn response() -> Frame {
    let task = "task-20261111-153001-q1w2".parse().unwrap();
    Frame::Response(Response::ok(
        RequestId(1),
        Reply::ResumedOutsideRound {
            tasks: vec![task],
            outside: vec!["task-20261111-153001-q1w2".parse().unwrap()],
        },
    ))
}

#[test]
fn older_formats_project_outside_round_resume_to_applied() {
    for format in [
        ReplyFormat::Legacy,
        ReplyFormat::Split,
        ReplyFormat::Plan,
        ReplyFormat::Executor,
        ReplyFormat::Versions,
        ReplyFormat::FailedReason,
        ReplyFormat::Swap,
        ReplyFormat::Shares,
    ] {
        let line = response().to_line_for(format).unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert!(!line.contains("resumed_outside_round"), "{format:?}: {line}");
        assert!(!line.contains("outside"), "{value}");
        assert!(line.contains("applied"));
    }
}

#[test]
fn protocol_twelve_carries_the_outside_round_reply() {
    let request = r#"{"protocol":12,"id":1,"client":{"kind":"cli"},"request":{"command":"status","target":null}}"#;
    let (_, format) = Request::from_line_negotiated(request).unwrap();
    let line = response().to_line_for(format).unwrap();
    assert!(line.contains("resumed_outside_round"));
    assert_eq!(Frame::from_line_negotiated(&line).unwrap(), response());
}
