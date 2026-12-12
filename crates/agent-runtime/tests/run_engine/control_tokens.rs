//! Optional credentials belong to a run lifetime, never a command check.

use super::*;
use agent_core::protocol::ControlToken;
use agent_runtime::control_tokens::{RunTokens, RuntimeSecrets, TokenError};

fn token() -> ControlToken {
    ControlToken::new("cafe".repeat(16))
}

fn failed() -> Result<ControlToken, TokenError> {
    Err(TokenError::Generate {
        source: std::io::ErrorKind::PermissionDenied.into(),
    })
}

#[tokio::test]
async fn optional_run_credentials_set_all_three_variables_and_leave_checks_unchanged() {
    let mut env = env().await;
    let registry = RunTokens::new(|| Ok(token()), RuntimeSecrets::default());
    env.engine = env.engine.with_control_tokens(registry.clone());
    env.finished("env-names AGENT_RUN_TASK AGENT_RUN_TOKEN AGENT_RUN_HOME")
        .await;
    assert_eq!(
        env.recorded(".fake-env-names"),
        format!(
            "AGENT_RUN_TASK={}\nAGENT_RUN_TOKEN={}\nAGENT_RUN_HOME={}\n",
            env.task,
            token().expose(),
            env.home.root().display()
        )
    );
    assert_eq!(registry.active().len(), 0);
    let job = env.job("done", Env::new_session());
    let checks = agent_runtime::run::check_environment(
        &Secrets::default(),
        env.engine.agent_binary_dir(),
        &[],
        env.home.root(),
        &job.identity,
    )
    .unwrap();
    assert_eq!(
        checks.iter().filter(|(name, _)| name.starts_with("AGENT_RUN_")).count(),
        0
    );
}

#[tokio::test]
async fn cancellation_revokes_a_credential_that_was_live_while_the_process_ran() {
    let mut env = env().await;
    let registry = RunTokens::new(|| Ok(token()), RuntimeSecrets::default());
    env.engine = env.engine.with_control_tokens(registry.clone());
    let cancel = CancellationToken::new();
    let job = env.job("hang", Env::new_session());
    let marker = env.worktree.path().join(".fake-child");
    let engine = env.engine.clone();
    let cancellation = cancel.clone();
    let running = tokio::spawn(async move { engine.run(job, &cancellation).await });
    eventually("the run's child", || marker.is_file()).await;
    assert_eq!(registry.active().len(), 1);
    cancel.cancel();
    assert_eq!(
        running.await.unwrap().unwrap(),
        RunVerdict::Interrupted {
            session: Some(SessionId::from_str(SESSION).unwrap())
        }
    );
    assert_eq!(registry.active().len(), 0);
    eventually("the stopped child", || is_gone(env.child())).await;
}

#[tokio::test]
async fn preparation_errors_and_entropy_failures_leave_no_live_registration() {
    let mut env = env().await;
    let registry = RunTokens::new(|| Ok(token()), RuntimeSecrets::default());
    env.engine = env.engine.with_control_tokens(registry.clone());
    let mut job = env.job("done", Env::new_session());
    job.working_dir = abs(&env.worktree.path().join("missing"));
    assert!(matches!(
        env.engine.run(job, &CancellationToken::new()).await,
        Err(RunError::Spawn { .. })
    ));
    assert_eq!(registry.active().len(), 0);
    let registry = RunTokens::new(failed, RuntimeSecrets::default());
    env.engine = env.engine.with_control_tokens(registry.clone());
    let error = env
        .engine
        .run(env.job("done", Env::new_session()), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunError::Credential { source: TokenError::Generate { source }, .. } if source.kind() == std::io::ErrorKind::PermissionDenied)
    );
    assert_eq!(registry.active().len(), 0);
    assert!(!env.worktree.path().join(".fake-child").try_exists().unwrap());
}

#[tokio::test]
async fn credentials_redact_attached_history_in_either_builder_order() {
    for tokens_first in [true, false] {
        let mut env = env().await;
        let run = "run-20261112-100001-r1r1".parse().unwrap();
        let recorded = crate::activity_support::start(&env.home, env.task.clone(), run);
        let history = recorded.history.clone();
        let registry = RunTokens::new(|| Ok(token()), RuntimeSecrets::default());
        env.engine = if tokens_first {
            env.engine.with_control_tokens(registry).with_history(recorded.history)
        } else {
            env.engine.with_history(recorded.history).with_control_tokens(registry)
        };
        env.finished("done").await;
        history.record(agent_core::history::Record::Step(Box::new(agent_core::history::Step {
            run: "run-20261112-100001-r1r1".parse().unwrap(),
            number: 100.try_into().unwrap(),
            at: "2026-11-12T10:00:00Z".parse().unwrap(),
            event: agent_core::cli::ActivityEvent::Text(token().expose().to_owned()),
        })));
        recorded.writer.close().unwrap();
        let events = agent_runtime::history::Reader::open(&env.home.history_file())
            .unwrap()
            .steps_of_task(&env.task)
            .unwrap();
        assert_eq!(
            events.last().unwrap().value.event,
            agent_core::cli::ActivityEvent::Text("[REDACTED]".to_owned())
        );
    }
}

#[tokio::test]
async fn a_failed_launch_preparation_after_issuing_a_credential_revokes_it() {
    let mut env = env().await;
    let registry = RunTokens::new(|| Ok(token()), RuntimeSecrets::default());
    env.engine = env.engine.with_control_tokens(registry.clone());
    let blocked = env.home.task_dir(&env.task).join("session-prompt.md");
    std::fs::create_dir_all(&blocked).unwrap();
    let error = env
        .engine
        .run(env.job("done", Env::new_session()), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error, RunError::LayDown { .. }));
    assert_eq!(registry.active().len(), 0);
    assert!(!env.worktree.path().join(".fake-child").try_exists().unwrap());
}

#[tokio::test]
async fn a_run_token_is_scrubbed_when_reading_the_stderr_fails() {
    let mut env = env().await;
    let registry = RunTokens::new(|| Ok(token()), RuntimeSecrets::default());
    env.engine = env.engine.with_control_tokens(registry.clone());
    let cancel = CancellationToken::new();
    let job = env.job("hang", Env::new_session());
    let marker = env.worktree.path().join(".fake-child");
    let dir = env.home.run_dir(&job.task, &job.run);
    let engine = env.engine.clone();
    let cancellation = cancel.clone();
    let running = tokio::spawn(async move { engine.run(job, &cancellation).await });
    eventually("the run's child", || marker.is_file()).await;
    let leaked = format!("{{\"token\":\"{}\"}}\n", "cafe".repeat(16));
    std::fs::write(dir.join("out.jsonl"), &leaked).unwrap();
    std::fs::write(dir.join("outcome.json"), &leaked).unwrap();
    // A directory where the stderr file is makes reading it fail after the run's process has ended.
    std::fs::remove_file(dir.join("err.log")).unwrap();
    std::fs::create_dir(dir.join("err.log")).unwrap();
    cancel.cancel();

    running
        .await
        .unwrap()
        .expect_err("the stderr of the run cannot be read");

    assert_eq!(registry.active().len(), 0);
    let stdout = std::fs::read_to_string(dir.join("out.jsonl")).unwrap();
    let outcome = std::fs::read_to_string(dir.join("outcome.json")).unwrap();
    assert!(!stdout.contains(&"cafe".repeat(16)), "{stdout}");
    assert!(!outcome.contains(&"cafe".repeat(16)), "{outcome}");
}
