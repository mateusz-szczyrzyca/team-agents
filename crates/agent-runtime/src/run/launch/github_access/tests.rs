use super::super::{env_name, identity_env};
use super::*;
use crate::git::CommitIdentity;
use agent_core::config::AbsolutePath;
use std::str::FromStr;

#[test]
fn github_access_environment_table_preserves_inherit_and_replaces_restricted_credentials() {
    for agent_token in [false, true] {
        let agent_env = if agent_token {
            "[agent_env]\nGH_TOKEN = 'daemon-write'\nGITHUB_TOKEN = 'daemon-write'\n"
        } else {
            ""
        };
        let secrets = Secrets::parse(
            &format!("github_token = 'daemon-write'\ngithub_read_token = 'read-token-λ'\n{agent_env}"),
            0o600,
        )
        .unwrap();
        for access in [AgentAccess::Inherit, AgentAccess::Read, AgentAccess::None] {
            let changes = environment(access, &secrets, Path::new("/tasks/one")).unwrap();
            if access == AgentAccess::Inherit {
                assert_eq!(changes, Environment::default());
                continue;
            }
            assert_eq!(
                changes.set.get(&env_name("GH_CONFIG_DIR").unwrap()).map(String::as_str),
                Some("/tasks/one/gh-empty")
            );
            assert_eq!(changes.git.first(), Some(&("credential.helper", String::new())));
            let expected = if access == AgentAccess::Read {
                Some("read-token-λ")
            } else {
                None
            };
            for variable in ["GH_TOKEN", "GITHUB_TOKEN"] {
                assert_eq!(
                    changes.set.get(&env_name(variable).unwrap()).map(String::as_str),
                    expected
                );
            }
            assert_eq!(
                changes.remove,
                vec![env_name("GH_TOKEN").unwrap(), env_name("GITHUB_TOKEN").unwrap()]
            );
            assert_eq!(changes.git.len(), if access == AgentAccess::Read { 2 } else { 1 });
            let mut env = BTreeMap::from([
                (env_name("GH_TOKEN").unwrap(), "account-write".to_owned()),
                (env_name("GITHUB_TOKEN").unwrap(), "account-write".to_owned()),
            ]);
            changes.apply(&mut env).unwrap();
            for variable in ["GH_TOKEN", "GITHUB_TOKEN"] {
                assert_eq!(env.get(&env_name(variable).unwrap()).map(String::as_str), expected);
            }
        }
    }
}

#[test]
fn github_access_read_without_token_returns_the_configuration_error() {
    let error = environment(AgentAccess::Read, &Secrets::default(), Path::new("/tasks/one")).unwrap_err();
    assert!(matches!(
        error,
        RunError::GithubAccess(agent_core::config::GithubAccessError)
    ));
}

#[test]
fn github_access_signed_hooked_sandboxed_runs_have_enough_git_slots() {
    let key = AbsolutePath::from_str("/keys/signing").unwrap();
    let identity = CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), Some(key));
    let mut env: BTreeMap<_, _> = identity_env(&identity, Some(Path::new("/hooks")))
        .unwrap()
        .into_iter()
        .map(|(key, value)| (env_name(key).unwrap(), value))
        .collect();
    let secrets = Secrets::parse("github_read_token = 'read-token'", 0o600).unwrap();
    environment(AgentAccess::Read, &secrets, Path::new("/tasks/one"))
        .unwrap()
        .apply(&mut env)
        .unwrap();
    add_git_config(&mut env, "maintenance.auto", "false").unwrap();
    assert_eq!(
        env.get(&env_name("GIT_CONFIG_COUNT").unwrap()).map(String::as_str),
        Some("7")
    );
}

#[tokio::test]
async fn github_access_command_checks_follow_policy_and_create_empty_gh_directory() {
    let dir = tempfile::tempdir().unwrap();
    let binary = AbsolutePath::from_str("/opt/bin").unwrap();
    let identity = CommitIdentity::new("Agent".into(), "agent@example.com".into(), None);
    let secrets = Secrets::parse(
        "github_read_token = 'read-token'\n[agent_env]\nGH_TOKEN = 'write-token'\nGITHUB_TOKEN = 'write-token'",
        0o600,
    )
    .unwrap();
    for access in [AgentAccess::Inherit, AgentAccess::Read, AgentAccess::None] {
        let task = dir.path().join(format!("{access:?}"));
        let env: BTreeMap<_, _> =
            super::super::check_environment_with_access(&secrets, &binary, &[], dir.path(), &identity, access, &task)
                .await
                .unwrap()
                .into_iter()
                .collect();
        let expected = match access {
            AgentAccess::Inherit => Some("write-token"),
            AgentAccess::Read => Some("read-token"),
            AgentAccess::None => None,
        };
        assert_eq!(env.get("GH_TOKEN").map(String::as_str), expected);
        assert_eq!(env.get("GITHUB_TOKEN").map(String::as_str), expected);
        if access == AgentAccess::Inherit {
            assert_eq!(env.get("GH_CONFIG_DIR"), None);
        } else {
            let directory = Path::new(env.get("GH_CONFIG_DIR").unwrap());
            assert_eq!(directory, task.join("gh-empty"));
            assert_eq!(std::fs::read_dir(directory).unwrap().count(), 0);
        }
    }
}
