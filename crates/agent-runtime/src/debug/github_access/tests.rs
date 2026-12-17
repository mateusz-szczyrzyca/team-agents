use super::*;

#[test]
fn github_access_debug_reports_modes_and_warns_only_for_shared_write_tokens() {
    for access in ["inherit", "read", "none"] {
        let config = Config::from_toml_str(&format!(
            "[github]\nagent_access = '{access}'\n[agents.one]\ncli = 'claude'\n[tiers]\nnormal = ['one']"
        ))
        .unwrap();
        for source in ["agent", "inherited", "different"] {
            let agent = if source == "agent" {
                "[agent_env]\nGITHUB_TOKEN = 'daemon-write'"
            } else {
                ""
            };
            let secrets = Secrets::parse(
                &format!("github_token = 'daemon-write'\ngithub_read_token = 'read-token'\n{agent}"),
                0o600,
            )
            .unwrap();
            let inherited = if source == "inherited" {
                vec![("GH_TOKEN".into(), "daemon-write".into())]
            } else {
                vec![]
            };
            let expected = if access == "inherit" && source != "different" {
                format!("github: agents {access}; warning: agents hold the daemon's GitHub token")
            } else {
                format!("github: agents {access}")
            };
            assert_eq!(line(&config, &secrets, inherited), expected);
        }
    }
}

#[test]
fn github_access_debug_sees_account_secrets_and_public_account_overrides() {
    let config = Config::from_toml_str("[accounts.work]\nowner = 'work'\n[accounts.work.env]\nGH_TOKEN = 'different'\n[agents.work-one]\ncli = 'claude'\naccount = 'work'\n[tiers]\nnormal = ['work-one']").unwrap();
    let inherited = || vec![("GH_TOKEN".into(), "daemon-write".into())];
    let safe = Secrets::parse("github_token = 'daemon-write'", 0o600).unwrap();
    assert_eq!(line(&config, &safe, inherited()), "github: agents inherit");
    let shared = Secrets::parse(
        "github_token = 'daemon-write'\n[account_env.work]\nGH_TOKEN = 'daemon-write'",
        0o600,
    )
    .unwrap();
    assert_eq!(
        line(&config, &shared, inherited()),
        "github: agents inherit; warning: agents hold the daemon's GitHub token"
    );
}

#[test]
fn github_access_debug_labels_its_configured_only_comparison() {
    let config = Config::from_toml_str("[agents.one]\ncli = 'claude'\n[tiers]\nnormal = ['one']").unwrap();
    let secrets = Secrets::parse(
        "github_token = 'daemon-write'\n[agent_env]\nGH_TOKEN = 'daemon-write'",
        0o600,
    )
    .unwrap();
    assert_eq!(
        configured_line(&config, &secrets),
        "github: agents inherit; warning: agents hold the daemon's GitHub token; configured credentials only"
    );
    assert_eq!(
        configured_line(&config, &Secrets::default()),
        "github: agents inherit; configured credentials only"
    );
}
