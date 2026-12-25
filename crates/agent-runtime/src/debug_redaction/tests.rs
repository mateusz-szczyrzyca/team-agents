use std::os::unix::ffi::OsStringExt;

use super::*;

#[test]
fn cuts_all_configured_values_and_suffix_selected_environment_values_exactly() {
    let secrets = Secrets::parse(
        "github_token = 'github-value'\n[agent_env]\nMODEL = 'modèle-value'\n[notification_env]\nCHAT = 'chat-value'\n",
        0o600,
    )
    .unwrap();
    let environment = [
        ("AUTH_TOKEN", "token-value"),
        ("MY_SECRET", "secret-value"),
        ("DB_PASSWORD", "password-value"),
        ("API_KEY", "key-value"),
        ("NOT_TOKEN_SUFFIX", "public-value"),
        ("lowercase_key", "case-sensitive-value"),
        ("EMPTY_KEY", ""),
    ]
    .map(|(key, value)| (OsString::from(key), OsString::from(value)));
    let cut = SecretsCut::new(&secrets, environment);

    assert_eq!(
        cut.redact("github-value modèle-value chat-value token-value secret-value password-value key-value public-value case-sensitive-value github-ValuE".as_bytes()),
        b"<cut> <cut> <cut> <cut> <cut> <cut> <cut> public-value case-sensitive-value github-ValuE"
    );
}

#[test]
fn cuts_longest_overlapping_values_and_repeated_occurrences_without_redacting_debug() {
    let secrets = Secrets::parse("github_token = 'abc'\n", 0o600).unwrap();
    let cut = SecretsCut::new(&secrets, [("LONG_SECRET".into(), "abcdef".into())]);

    assert_eq!(cut.redact(b"abcdef abc abcdef"), b"<cut> <cut> <cut>");
    assert!(!format!("{cut:?}").contains("abc"));
}

#[test]
fn preserves_binary_bytes_and_cuts_non_utf8_environment_values() {
    let cut = SecretsCut::new(
        &Secrets::default(),
        [("BINARY_KEY".into(), OsString::from_vec(vec![0xfe, 0xfd]))],
    );

    assert_eq!(cut.redact(&[0xff, 0xfe, 0xfd, 0x00]), b"\xff<cut>\x00");
    assert_eq!(cut.redact(&[]), Vec::<u8>::new());
}

#[test]
fn review_daemon_redacts_decoded_json_secrets_in_text_and_bytes() {
    let cut = SecretsCut::new(&Secrets::default(), [("API_KEY".into(), "quote\"secret".into())]);
    for line in [
        r#"{"message":"quote\"secret","level":"WARN"}"#,
        r#"{"message":"\u0071uote\"secret","level":"WARN"}"#,
    ] {
        let expected = serde_json::json!({"message": "<cut>", "level": "WARN"});
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&cut.redact_text(line)).unwrap(),
            expected
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&cut.redact(line.as_bytes())).unwrap(),
            expected
        );
    }
}

#[test]
fn cuts_the_secrets_of_every_account() {
    let secrets = Secrets::parse(
        "[account_env.comp-claude]\nCLAUDE_CODE_OAUTH_TOKEN = 'MARKER-7f3a'\n[account_env.mateusz-claude]\nOTHER = 'MARKER-9b2c'\n",
        0o600,
    )
    .unwrap();
    let cut = SecretsCut::new(&secrets, []);

    assert_eq!(cut.redact(b"a MARKER-7f3a b MARKER-9b2c c"), b"a <cut> b <cut> c");
}

#[test]
fn github_access_read_token_is_cut_from_plain_json_and_binary_debug_artifacts() {
    let secrets = Secrets::parse("github_read_token = 'read-token-λ'", 0o600).unwrap();
    let cut = SecretsCut::new(&secrets, []);
    assert_eq!(cut.redact_text("read-token-λ"), "<cut>");
    assert_eq!(cut.redact(b"\xffread-token-\xce\xbb"), b"\xff<cut>");
    assert_eq!(
        cut.redact_text(r#"{"token":"read-token-\u03bb"}"#),
        r#"{"token":"<cut>"}"#
    );
}

#[test]
fn stage_tokens_are_cut_from_debug_artifacts() {
    let secrets = Secrets::parse("[stage_tokens]\ndeploy = 'stage-secret-7f3a'\n", 0o600).unwrap();
    let cut = SecretsCut::new(&secrets, []);

    assert_eq!(cut.redact_text("value stage-secret-7f3a"), "value <cut>");
    assert_eq!(cut.redact(b"raw stage-secret-7f3a"), b"raw <cut>");
}
