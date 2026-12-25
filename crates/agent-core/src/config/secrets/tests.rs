use super::*;
use crate::config::CheckName;

const OWNER_ONLY: u32 = 0o600;

fn check_name(name: &str) -> CheckName {
    name.parse().expect("a valid check name")
}

#[test]
fn stage_tokens_are_read_and_hidden_in_debug_output() {
    let secrets = Secrets::parse(
        r#"
github_token = "ghp_example"

[stage_tokens]
deploy = "stage-secret-value"
"#,
        OWNER_ONLY,
    )
    .unwrap();

    assert_eq!(secrets.stage_tokens().len(), 1);
    assert_eq!(
        secrets.stage_tokens().get(&check_name("deploy")).map(Secret::expose),
        Some("stage-secret-value")
    );
    let shown = format!("{secrets:?} {:?}", secrets.stage_tokens());
    assert!(!shown.contains("stage-secret-value"), "{shown}");
    assert!(shown.contains("<redacted>"), "{shown}");
}

#[test]
fn a_stage_token_with_a_newline_is_refused() {
    let err = Secrets::parse("[stage_tokens]\ndeploy = \"first\\nsecond\"\n", OWNER_ONLY).unwrap_err();
    assert!(matches!(err, SecretsError::Parse { .. }), "{err:?}");
}

#[test]
fn secrets_without_stage_tokens_read_as_before() {
    let secrets = Secrets::parse(
        r#"
github_token = "ghp_example"

[agent_env]
MODEL_KEY = "model-secret"

[notification_env]
NOTIFY_KEY = "notify-secret"
"#,
        OWNER_ONLY,
    )
    .unwrap();

    assert!(secrets.stage_tokens().is_empty());
    assert_eq!(secrets.github_token().map(Secret::expose), Some("ghp_example"));
    assert_eq!(
        secrets
            .agent_env()
            .get(&"MODEL_KEY".parse().expect("a valid environment name"))
            .map(Secret::expose),
        Some("model-secret")
    );
    assert_eq!(
        secrets
            .notification_env()
            .get(&"NOTIFY_KEY".parse().expect("a valid environment name"))
            .map(Secret::expose),
        Some("notify-secret")
    );
}
