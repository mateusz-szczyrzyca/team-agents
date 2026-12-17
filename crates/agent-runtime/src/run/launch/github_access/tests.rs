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
                vec![
                    env_name("GH_TOKEN").unwrap(),
                    env_name("GITHUB_TOKEN").unwrap(),
                    env_name("GIT_CONFIG_PARAMETERS").unwrap()
                ]
            );
            assert_eq!(changes.git.len(), if access == AgentAccess::Read { 2 } else { 1 });
            let mut env = BTreeMap::from([
                (env_name("GH_TOKEN").unwrap(), "account-write".to_owned()),
                (env_name("GITHUB_TOKEN").unwrap(), "account-write".to_owned()),
            ]);
            assert_eq!(changes.apply(&mut env).unwrap(), changes.remove);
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
        let environment = super::super::check_environment_with_access(
            &secrets,
            &binary,
            &[],
            super::super::EnvironmentLocation {
                home: dir.path(),
                task_dir: &task,
                access,
            },
            &identity,
        )
        .await
        .unwrap();
        let expected_removals = if access == AgentAccess::Inherit {
            vec![]
        } else {
            vec![
                env_name("GH_TOKEN").unwrap(),
                env_name("GITHUB_TOKEN").unwrap(),
                env_name("GIT_CONFIG_PARAMETERS").unwrap(),
            ]
        };
        assert_eq!(environment.remove, expected_removals);
        let env: BTreeMap<_, _> = environment
            .env
            .into_iter()
            .map(|(name, value)| (name.as_str().to_owned(), value))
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

#[test]
fn github_access_effective_helpers_clear_global_and_url_scoped_credentials_without_network() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("gitconfig");
    std::fs::write(&config, "[credential]\nhelper = \"!printf 'username=user\\npassword=global-write\\n'\"\n[credential \"https://example.com\"]\nhelper = \"!printf 'username=user\\npassword=url-write\\n'\"\n").unwrap();
    let secrets = Secrets::parse("github_read_token = 'read-token'", 0o600).unwrap();
    for access in [AgentAccess::Inherit, AgentAccess::Read, AgentAccess::None] {
        let identity = CommitIdentity::new("Agent".into(), "agent@example.com".into(), None);
        let mut env: BTreeMap<_, _> = identity_env(&identity, None)
            .unwrap()
            .into_iter()
            .map(|(key, value)| (env_name(key).unwrap(), value))
            .collect();
        environment(access, &secrets, dir.path())
            .unwrap()
            .apply(&mut env)
            .unwrap();
        let mut command = Command::new("git");
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .env("GIT_TERMINAL_PROMPT", "0");
        command.envs(env.iter().map(|(key, value)| (key.as_str(), value)));
        let mut child = command
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=example.com\n\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        match access {
            AgentAccess::Inherit => {
                assert_eq!(output.status.code(), Some(0));
                assert_eq!(
                    String::from_utf8(output.stdout).unwrap(),
                    "protocol=https\nhost=example.com\nusername=user\npassword=global-write\n"
                );
            }
            AgentAccess::Read => {
                assert_eq!(output.status.code(), Some(0));
                assert_eq!(
                    String::from_utf8(output.stdout).unwrap(),
                    "protocol=https\nhost=example.com\nusername=x-access-token\npassword=read-token\n"
                );
            }
            AgentAccess::None => {
                assert_eq!(output.status.code(), Some(128));
                assert_eq!(output.stdout, b"");
            }
        }
        assert!(!format!("{:?}", command.get_args()).contains("read-token"));
    }
}

#[tokio::test]
async fn github_access_reused_directory_removes_previous_login_for_restricted_launches() {
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh-empty");
    for access in [AgentAccess::Read, AgentAccess::None] {
        std::fs::create_dir_all(gh.join("nested")).unwrap();
        std::fs::write(gh.join("hosts.yml"), "stored-login").unwrap();
        std::fs::write(gh.join("nested/config.yml"), "stored-config").unwrap();
        prepare_directory(access, dir.path()).await.unwrap();
        assert_eq!(std::fs::read_dir(&gh).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn github_access_inherit_preserves_a_user_variable_named_like_old_metadata() {
    use crate::process::{ExitReport, ProcessSpec, Supervisor};
    use std::num::NonZeroUsize;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Secrets::parse("[agent_env]\nAGENT_INTERNAL_REMOVE_ENV = 'HOME'", 0o600).unwrap();
    let identity = CommitIdentity::new("Agent".into(), "agent@example.com".into(), None);
    let env = super::super::check_environment(
        &secrets,
        &AbsolutePath::from_str("/usr/bin").unwrap(),
        &[],
        dir.path(),
        &identity,
    )
    .unwrap()
    .into_iter()
    .map(|(name, value)| (EnvName::from_str(&name).unwrap(), value))
    .collect();
    let spec = ProcessSpec {
        remove: Vec::new(),
        program: "sh".parse().unwrap(),
        args: vec!["-c".into(), "printf '%s' \"$AGENT_INTERNAL_REMOVE_ENV\"".into()],
        env,
        working_dir: AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap(),
        stdout_file: dir.path().join("stdout"),
        stderr_file: dir.path().join("stderr"),
    };
    let mut child = Supervisor::new(NonZeroUsize::new(1).unwrap())
        .spawn(&spec)
        .await
        .unwrap();
    assert_eq!(child.wait().await.unwrap(), ExitReport::Exited { code: 0 });
    assert_eq!(std::fs::read_to_string(&spec.stdout_file).unwrap(), "HOME");
}

#[test]
fn github_access_restricted_policy_removes_configured_git_parameters() {
    let secrets = Secrets::parse("github_read_token = 'read-token'", 0o600).unwrap();
    let name = env_name("GIT_CONFIG_PARAMETERS").unwrap();
    for access in [AgentAccess::Read, AgentAccess::None] {
        let changes = environment(access, &secrets, Path::new("/tasks/one")).unwrap();
        let mut env = BTreeMap::from([(name.clone(), "'credential.helper=!printf stored-login'".into())]);
        changes.apply(&mut env).unwrap();
        assert_eq!(env.get(&name), None);
        assert!(changes.remove.contains(&name));
    }
}
