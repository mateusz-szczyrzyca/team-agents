use super::*;

#[test]
fn github_access_read_token_is_redacted_in_literal_and_debug_escaped_history_text() {
    let secrets = Secrets::parse(r#"github_read_token = 'read-token-λ"line'"#, 0o600).unwrap();
    let redactor = Redactor::new(secrets);
    assert_eq!(redactor.text(r#"read-token-λ"line"#), "[REDACTED]");
    assert_eq!(redactor.text(r#"read-token-λ\"line"#), "[REDACTED]");
}
