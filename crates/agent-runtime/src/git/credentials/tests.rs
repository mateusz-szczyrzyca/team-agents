//! Daemon HTTPS credential selection, real helper behavior and recorded-call secrecy.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use agent_core::config::{AbsolutePath, EnvName, Secret};
use tokio::io::AsyncWriteExt;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::super::{CommitIdentity, Git, GitOperation, Reach, arg};

const TOKEN: &str = "invented-daemon-token-'$()";

fn fixture(remote: &str, token: bool) -> (tempfile::TempDir, Git) {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("git");
    std::fs::write(&script, r#"#!/bin/sh
printf '%s\n' "$@" >> argv
if test "$1" = -c; then shift 2; fi
if test "$1" = remote; then
    printf '%s\n' "$TEST_REMOTE"
else
    printf '%s' "${AGENT_GIT_TOKEN-}" > token
    printf '%s\n' "${GIT_CONFIG_COUNT-}" "${GIT_CONFIG_KEY_0-}" "${GIT_CONFIG_VALUE_0-}" "${GIT_CONFIG_KEY_1-}" "${GIT_CONFIG_VALUE_1-}" > config
    printf '%s' "${GIT_CONFIG_PARAMETERS-unset}" > parameters
fi
"#).unwrap();
    std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let git = Git::new(
        AbsolutePath::from_str(root.path().to_str().unwrap()).unwrap(),
        CommitIdentity::new("Daemon".to_owned(), "daemon@example.com".to_owned(), None),
    )
    .with_env(EnvName::from_str("PATH").unwrap(), root.path().to_str().unwrap())
    .with_env(EnvName::from_str("TEST_REMOTE").unwrap(), remote)
    .with_env(EnvName::from_str("AGENT_GIT_TOKEN").unwrap(), "")
    .with_env(EnvName::from_str("GIT_CONFIG_KEY_1").unwrap(), "")
    .with_env(EnvName::from_str("GIT_CONFIG_VALUE_1").unwrap(), "")
    .with_env(EnvName::from_str("GIT_CONFIG_COUNT").unwrap(), "1")
    .with_env(EnvName::from_str("GIT_CONFIG_KEY_0").unwrap(), "credential.helper")
    .with_env(EnvName::from_str("GIT_CONFIG_VALUE_0").unwrap(), "old-helper")
    .with_env(
        EnvName::from_str("GIT_CONFIG_PARAMETERS").unwrap(),
        "'credential.helper=old-helper'",
    )
    .with_github_token(token.then(|| Secret::try_from(TOKEN.to_owned()).unwrap()));
    (root, git)
}

#[tokio::test]
async fn daemon_credentials_network_environment_table() {
    for (remote, token) in [
        ("https://github.com/example/repo.git", true),
        ("ssh://git@github.com/example/repo.git", true),
        ("git@github.com:example/repo.git", true),
        ("/local/repo.git", true),
        ("http://example.com/repo.git", true),
        ("https://example.com/repo.git", true),
        ("https://github.com/example/repo.git", false),
    ] {
        let (root, git) = fixture(remote, token);
        git.run(GitOperation::Fetch, Reach::Network, &[arg("fetch"), arg("origin")])
            .await
            .unwrap();
        // Git receives the credential privately and chooses the helper by its host-scoped key.
        assert_eq!(
            std::fs::read_to_string(root.path().join("token")).unwrap(),
            if token { TOKEN } else { "" }
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("config")).unwrap(),
            "1\ncredential.helper\nold-helper\n\n\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("parameters")).unwrap(),
            "'credential.helper=old-helper'"
        );
        let argv = std::fs::read_to_string(root.path().join("argv")).unwrap();
        assert!(!argv.contains(TOKEN));
        assert!(!argv.contains("get-url"), "{argv}");
        if token {
            assert!(argv.contains("credential.https://github.com.helper=\n"), "{argv}");
            assert!(argv.contains("credential.https://github.com.helper=!"), "{argv}");
            assert!(argv.contains("$AGENT_GIT_TOKEN"), "{argv}");
        } else {
            assert_eq!(argv, "-c\ncommit.gpgsign=false\nfetch\norigin\n");
        }
        assert!(!format!("{git:?}").contains(TOKEN));
    }
}

#[tokio::test]
async fn daemon_credentials_local_commands_and_push_url_selection() {
    let (root, git) = fixture("https://github.com/example/repo.git", true);
    git.run(GitOperation::Status, Reach::Local, &[arg("status")])
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(root.path().join("token")).unwrap(), "");
    assert_eq!(
        std::fs::read_to_string(root.path().join("argv")).unwrap(),
        "-c\ncommit.gpgsign=false\nstatus\n"
    );
    git.run(GitOperation::Push, Reach::Network, &[arg("push"), arg("origin")])
        .await
        .unwrap();
    let argv = std::fs::read_to_string(root.path().join("argv")).unwrap();
    assert!(!argv.contains("get-url"), "{argv}");
    assert!(argv.contains("credential.https://github.com.helper=!"), "{argv}");
    assert!(argv.ends_with("push\norigin\n"), "{argv}");
    assert_eq!(std::fs::read_to_string(root.path().join("token")).unwrap(), TOKEN);
}

#[tokio::test]
async fn daemon_credentials_real_helper_resets_old_credentials() {
    for (protocol, host, expected) in [
        ("https", "github.com", TOKEN),
        ("http", "github.com", "old-token"),
        ("https", "example.com", "old-token"),
        ("https", "github.com.example.com", "old-token"),
        ("ssh", "github.com", "old-token"),
    ] {
        let (_root, git) = fixture("https://github.com/example/repo.git", true);
        let mut command = tokio::process::Command::new("/usr/bin/git");
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env(
                "GIT_CONFIG_PARAMETERS",
                "'credential.helper=!f() { printf \"%s\\n\" username=x-access-token password=old-token; }; f'",
            );
        git.network_environment(GitOperation::Push, Reach::Network, &mut command)
            .await
            .unwrap();
        let env: BTreeMap<_, _> = command.as_std().get_envs().collect();
        assert_eq!(env.get(OsStr::new("AGENT_GIT_TOKEN")), Some(&Some(OsStr::new(TOKEN))));
        command
            .args(["credential", "fill"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("protocol={protocol}\nhost={host}\n\n").as_bytes())
            .await
            .unwrap();
        let result = child.wait_with_output().await.unwrap();
        assert!(result.status.success(), "{protocol} {host}: {result:?}");
        assert_eq!(
            String::from_utf8(result.stdout).unwrap(),
            format!("protocol={protocol}\nhost={host}\nusername=x-access-token\npassword={expected}\n")
        );
        assert_eq!(result.stderr, [] as [u8; 0]);
    }
}

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
        struct Fields<'a>(&'a mut Vec<String>);
        impl tracing::field::Visit for Fields<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push(format!("{}={value:?}", field.name()));
            }
        }
        event.record(&mut Fields(&mut self.0.lock().unwrap()));
    }
}

#[tokio::test]
async fn daemon_credentials_history_calls_and_logs_never_include_token() {
    let (root, git) = fixture("https://github.com/example/repo.git", true);
    let events = Events::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());
    git.run(GitOperation::Push, Reach::Network, &[arg("push"), arg("origin")])
        .with_subscriber(subscriber)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(root.path().join("token")).unwrap(), TOKEN);
    let recorded = events.0.lock().unwrap();
    assert!(
        recorded
            .iter()
            .any(|field| field.starts_with("call=") && field.contains("push")),
        "{recorded:?}"
    );
    assert!(recorded.iter().all(|field| !field.contains(TOKEN)), "{recorded:?}");
}

#[test]
fn daemon_credentials_shared_factory_covers_checkout_and_deferred_handles() {
    use crate::git::task::TaskGit;
    use crate::settings::Settings;
    use crate::store::Home;
    use agent_core::config::{Config, Secrets};

    let (root, git) = fixture("https://github.com/example/repo.git", false);
    let settings = Settings {
        config: Config::from_toml_str("[agents.coder]\ncli='codex'\n[investigators.reviewer]\ncli='codex'\n[tiers]\nnormal=['coder']\n[repos.example]\nbase_branch='main'\ngate=['true']\n").unwrap(),
        secrets: Secrets::parse("github_token='invented-factory-token'", 0o600).unwrap(),
    };
    let home = Home::new(&AbsolutePath::from_str(root.path().to_str().unwrap()).unwrap());
    let factory = TaskGit::from_settings(home, &settings);
    let task = "task-20261217-020950-abcd".parse().unwrap();
    for handle in [
        factory.checkout(git.dir.clone(), git.identity.clone()),
        factory.clone().git(&task, &git.dir, git.identity.clone()),
    ] {
        assert_eq!(
            handle.github_token.as_ref().map(Secret::expose),
            Some("invented-factory-token")
        );
        assert!(!format!("{handle:?}").contains("invented-factory-token"));
    }
}
