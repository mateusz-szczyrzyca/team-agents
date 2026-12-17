use super::*;

#[test]
fn github_access_settings_reason_names_both_keys() {
    let error = SettingsError::GithubAccess(agent_core::config::GithubAccessError);

    assert_eq!(
        settings_reason(&error),
        "[github] agent_access = read requires github_read_token in secrets.toml"
    );
}
