//! Byte-prefix and credential boundaries of recorded output.
use super::*;

fn call(bytes: Vec<u8>) -> Call {
    Call {
        tool: Tool::Git,
        operation: "read".to_owned(),
        args: vec![],
        dir: None,
        duration_ms: 0,
        code: Some(0),
        outcome: Outcome::Ok,
        stdout_bytes: u64::try_from(bytes.len()).unwrap(),
        stdout: bytes,
        stderr: vec![],
        stderr_bytes: 0,
    }
}

#[test]
fn invalid_utf8_is_replaced_after_cutting_original_bytes() {
    let mut record = call(vec![0xff, b'A', b'B']);
    record.sanitize(&super::super::redact::Redactor::default(), 2);
    assert_eq!(String::from_utf8(record.stdout).unwrap(), "\u{fffd}A");
    assert_eq!(record.stdout_bytes, 3);
}

#[test]
fn utf8_character_crossing_the_cut_is_lossy() {
    let mut record = call("éZ".as_bytes().to_vec());
    record.sanitize(&super::super::redact::Redactor::default(), 1);
    assert_eq!(String::from_utf8(record.stdout).unwrap(), "\u{fffd}");
}

#[test]
fn a_secret_in_the_replacement_marker_rejects_the_call() {
    let secrets = agent_core::config::Secrets::parse("github_token='RED'", 0o600).unwrap();
    let redactor = super::super::redact::Redactor::new(secrets);
    let mut record = call(b"RED".to_vec());
    assert!(!record.sanitize(&redactor, 4096));
}

#[test]
fn wire_metadata_does_not_encode_output_byte_arrays() {
    let original = call((0..=u8::MAX).collect());
    let json = serde_json::to_value(&original).unwrap();
    assert_eq!(json.get("stdout"), None);
    assert_eq!(json.get("stderr"), None);
    let decoded: Call = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.stdout_bytes, 256);
    assert_eq!(decoded.stdout, Vec::<u8>::new());
    assert_eq!(decoded.stderr, Vec::<u8>::new());
}
