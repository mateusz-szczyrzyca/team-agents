//! Completion requests carry only their own run's environment credential.
use super::*;
use agent_core::protocol::ControlToken;
use std::ffi::OsStr;

#[test]
fn completion_operations_carry_the_run_environment_credential() {
    let text: agent_core::state::RoomText = "reply 世界".to_owned().try_into().unwrap();
    let token = ControlToken::new("invented-carrier".into());
    for (request, expected) in [
        (
            RoomRequest::Post {
                text: text.clone(),
                reply_to: Some("M-1".parse().unwrap()),
                request: None,
            },
            RoomRequest::CarriedPost {
                text: text.clone(),
                reply_to: Some("M-1".parse().unwrap()),
                turn: token.clone(),
                request: None,
            },
        ),
        (
            RoomRequest::Pass { reason: text.clone() },
            RoomRequest::CarriedPass {
                reason: text,
                turn: token,
            },
        ),
    ] {
        assert_eq!(
            with_turn(request, Some(OsStr::new("invented-carrier"))).unwrap(),
            expected
        );
    }
}

#[test]
fn completion_operations_carry_the_run_environment_request_id() {
    let text: agent_core::state::RoomText = "reply".to_owned().try_into().unwrap();
    let request = RoomRequest::Post {
        text: text.clone(),
        reply_to: None,
        request: Some("try-1".parse().unwrap()),
    };
    let expected = RoomRequest::CarriedPost {
        text,
        reply_to: None,
        turn: ControlToken::new("invented-carrier".into()),
        request: Some("try-1".parse().unwrap()),
    };
    assert_eq!(
        with_turn(request, Some(OsStr::new("invented-carrier"))).unwrap(),
        expected
    );
}

#[test]
fn absent_credentials_and_reads_keep_the_legacy_request() {
    let request = RoomRequest::Post {
        text: "legacy".to_owned().try_into().unwrap(),
        reply_to: None,
        request: None,
    };
    assert_eq!(with_turn(request.clone(), None).unwrap(), request);
    let read = RoomRequest::Read { since: None };
    assert_eq!(
        with_turn(read.clone(), Some(OsStr::new("invented-carrier"))).unwrap(),
        read
    );
}

#[test]
fn invalid_credential_encoding_is_refused_without_exposing_its_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let result = with_turn(
        RoomRequest::Pass {
            reason: "pass".to_owned().try_into().unwrap(),
        },
        Some(OsStr::from_bytes(b"secret-\xff")),
    );
    assert!(matches!(result, Err(RoomInputError::CredentialEncoding)));
}
