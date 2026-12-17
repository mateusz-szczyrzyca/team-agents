//! Credential isolation exercised through the fake CLI and account environment.
use super::*;

async fn github_env(access: &str) -> Env {
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::new(&abs(home_dir.path()));
    let binary = fake_cli();
    let config = Config::from_toml_str(&format!(
        "[github]\nagent_access = '{access}'\n[accounts.work]\nowner = 'work'\n[accounts.work.env]\nGH_TOKEN = 'account-public-write'\n[agents.work-one]\ncli = 'claude'\naccount = 'work'\n[tiers]\nnormal = ['work-one']\n[binaries]\nclaude = '{binary}'"
    )).unwrap();
    let secrets = Secrets::parse("github_token = 'daemon-write'\ngithub_read_token = 'read-token-λ'\n[agent_env]\nGH_TOKEN = 'agent-write'\nGITHUB_TOKEN = 'agent-write'\n[account_env.work]\nGH_TOKEN = 'account-write'\nGITHUB_TOKEN = 'account-write'", 0o600).unwrap();
    let engine = RunEngine::new(EngineParts {
        store: Arc::new(StateStore::open(home.clone()).await.unwrap()),
        texts: Arc::new(
            HarnessPrompts::load(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
                &Language::default(),
            )
            .await
            .unwrap(),
        ),
        config: Arc::new(config),
        secrets: Arc::new(secrets),
        supervisor: Supervisor::new(NonZeroUsize::new(1).unwrap()),
        clock: SharedClock::new(FixedClock(now().as_utc())),
        local_offset: time::UtcOffset::UTC,
        timings: timings(),
        agent_binary_dir: abs(Path::new("/usr/local/bin")),
    });
    Env {
        home,
        _home_dir: home_dir,
        worktree: tempfile::tempdir().unwrap(),
        engine,
        task: TaskId::from_str("task-20261112-100000-t1t1").unwrap(),
    }
}

#[tokio::test]
async fn github_access_fake_cli_gets_effective_account_policy_without_internal_metadata() {
    for access in ["inherit", "read", "none"] {
        let env = github_env(access).await;
        let job = env.job(
            "env-names GH_TOKEN GITHUB_TOKEN GH_CONFIG_DIR AGENT_INTERNAL_REMOVE_ENV",
            Env::new_session(),
        );
        let verdict = env
            .engine
            .run_held_as(
                job,
                Some(&"work".parse().unwrap()),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await
            .unwrap();
        assert!(matches!(verdict, RunVerdict::Finished(_)), "{verdict:?}");
        let token = match access {
            "inherit" => "account-write",
            "read" => "read-token-λ",
            "none" => "<unset>",
            other => panic!("unexpected mode {other}"),
        };
        let gh_dir = if access == "inherit" {
            "<unset>".to_owned()
        } else {
            env.home
                .task_dir(&env.task)
                .join("gh-empty")
                .to_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            env.recorded(".fake-env-names"),
            format!(
                "GH_TOKEN={token}\nGITHUB_TOKEN={token}\nGH_CONFIG_DIR={gh_dir}\nAGENT_INTERNAL_REMOVE_ENV=<unset>\n"
            )
        );
        if access != "inherit" {
            assert_eq!(std::fs::read_dir(gh_dir).unwrap().count(), 0);
        }
    }
}
