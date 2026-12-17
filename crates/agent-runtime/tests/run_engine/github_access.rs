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
        let mut names =
            "env-names GH_TOKEN GITHUB_TOKEN GH_CONFIG_DIR AGENT_INTERNAL_REMOVE_ENV GIT_CONFIG_COUNT".to_owned();
        for slot in 0..8 {
            std::fmt::Write::write_fmt(
                &mut names,
                format_args!(" GIT_CONFIG_KEY_{slot} GIT_CONFIG_VALUE_{slot}"),
            )
            .expect("write to string");
        }
        let job = env.job(&names, Env::new_session());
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
            env.recorded(".fake-env-names")
                .lines()
                .take(4)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
            format!(
                "GH_TOKEN={token}\nGITHUB_TOKEN={token}\nGH_CONFIG_DIR={gh_dir}\nAGENT_INTERNAL_REMOVE_ENV=<unset>\n"
            )
        );
        let recorded = env.recorded(".fake-env-names");
        let variables: std::collections::BTreeMap<_, _> =
            recorded.lines().map(|line| line.split_once('=').unwrap()).collect();
        let count: usize = variables.get("GIT_CONFIG_COUNT").unwrap().parse().unwrap();
        let helpers: Vec<_> = (0..count)
            .filter_map(|slot| {
                let key = format!("GIT_CONFIG_KEY_{slot}");
                let value = format!("GIT_CONFIG_VALUE_{slot}");
                let name = variables.get(key.as_str()).unwrap();
                let value = variables.get(value.as_str()).unwrap();
                (*name == "credential.helper").then_some(*value)
            })
            .collect();
        let expected_helpers = match access {
            "inherit" => vec![],
            "read" => vec![
                "",
                "!f() { if test \"$1\" = get; then printf '%s\\n' 'username=x-access-token' \"password=$GH_TOKEN\"; fi; }; f",
            ],
            "none" => vec![""],
            other => panic!("unexpected mode {other}"),
        };
        assert_eq!(helpers, expected_helpers);
        if access != "inherit" {
            assert_eq!(std::fs::read_dir(gh_dir).unwrap().count(), 0);
        }
    }
}

#[tokio::test]
async fn github_access_read_token_is_redacted_before_history_rows_and_bytes_are_written() {
    use agent_core::history::{MaxTextBytes, Record, Step};
    use agent_runtime::history::{History, HistoryDb, Reader, Setup, TracingReporter};

    let env = github_env("read").await;
    let run = "run-20261112-100001-r1r1".parse().unwrap();
    let seeded = crate::activity_support::start(&env.home, env.task.clone(), run);
    seeded.writer.close().unwrap();
    let secrets = Secrets::parse("github_read_token = 'read-token-λ'", 0o600).unwrap();
    let started = History::start_with_secrets(
        HistoryDb::open(&env.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: 100.try_into().unwrap(),
        },
        secrets,
    )
    .unwrap();
    started.history.record(Record::Step(Box::new(Step {
        run: "run-20261112-100001-r1r1".parse().unwrap(),
        number: 1.try_into().unwrap(),
        at: now(),
        event: agent_core::cli::ActivityEvent::Text("read-token-λ".to_owned()),
    })));
    started.writer.close().unwrap();

    let steps = Reader::open(&env.home.history_file())
        .unwrap()
        .steps_of_task(&env.task)
        .unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(
        steps.first().unwrap().value.event,
        agent_core::cli::ActivityEvent::Text("[REDACTED]".to_owned())
    );
    let bytes = std::fs::read(env.home.history_file()).unwrap();
    assert!(
        !bytes
            .windows("read-token-λ".len())
            .any(|part| part == "read-token-λ".as_bytes())
    );
}
