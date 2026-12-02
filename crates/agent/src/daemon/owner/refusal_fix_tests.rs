//! Regression coverage for refusal accounting and cooldown selection at daemon boundaries.

use agent_core::state::RunEnd;
use agent_core::status::TaskStatus;

use super::fixture::{Daemon, pair_state};
use crate::daemon::notice::Notice;
use crate::fixtures::{at, run, solo_state, task, team_id};

#[tokio::test]
async fn every_non_refusal_run_end_clears_the_previous_count() {
    for end in [RunEnd::NoStatus { exit_code: None }, RunEnd::Stopped] {
        let mut state = solo_state();
        {
            let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            member.begin_run(run(1), at(0), None).unwrap();
        }
        state.record_limit_refusals(task(1), 1);
        let daemon = Daemon::new(&state, None);
        let (mut owner, _sinks) = daemon.bare_owner().await;

        owner
            .end_run(&task(1), &team_id(0), at(1), end, false, None, &mut Vec::new())
            .unwrap();

        assert_eq!(owner.parts.state.limit_refusals(&task(1)), 0);
    }
}

#[tokio::test]
async fn ordinary_ladder_takeover_skips_an_idle_refused_agent() {
    use super::takeover::Takeover;
    use agent_core::decide::ladder::Trouble;
    use agent_core::kinds::Role;

    let mut state = solo_state();
    state.keep_refused_until("claude-2".parse().unwrap(), at(10));
    let daemon = Daemon::new(&state, None);
    daemon.configure("[replacement]\nagents = [\"claude-2\"]\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    assert_eq!(
        owner.take_over(&task(1), Role::Solo, Trouble::NoStatus).unwrap(),
        Takeover::Nobody
    );
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-1"
    );
}

#[tokio::test]
async fn reused_task_waiting_for_a_fresh_assignment_observes_the_cooldown() {
    use crate::daemon::team::Why;

    let mut state = solo_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.begin_run(run(1), at(0), None).unwrap();
        member.end_run(at(1), RunEnd::Stopped).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    state.keep_refused_until("claude-1".parse().unwrap(), at(10));
    let daemon = Daemon::new(&state, None);
    daemon.scenario(1, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.reasons.insert(task(1), Why::Assigned("1.1".parse().unwrap()));

    owner.start_queued().await.unwrap();

    assert_eq!(owner.parts.state.find_task(&task(1)).unwrap().member.runs().len(), 1);
    assert_eq!(owner.runs.len(), 0);
}

#[tokio::test]
async fn recorded_worker_refusal_blocks_pool_requests_until_return() {
    use super::fixture::pair_state;
    use std::os::unix::fs::PermissionsExt;

    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("bus");
    let claimed = scripts.path().join("claimed");
    std::fs::write(&bus, r#"#!/bin/sh
case "$*" in
 *helper-list*) printf '%s\n' '[{"id":1,"from":"claude-1","from_task":"task-20261122-120000-aaaa","repo":"team-agents","branch":"main","status":"queued"}]' ;;
 *helper-next*) touch "$(dirname "$0")/claimed" ;;
 *) exit 1 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = pair_state();
    state.keep_refused_until("glm-1".parse().unwrap(), at(10));
    let daemon = Daemon::new(&state, Some(&bus));
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace(
            "[tiers]",
            "[agents.glm-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\"]",
        ),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.serve_pool_requests().await.unwrap();
    assert!(!claimed.exists());
    daemon.clock.advance(time::Duration::seconds(11));
    owner.serve_pool_requests().await.unwrap();
    assert!(claimed.exists());
}

#[tokio::test]
async fn live_quota_cooldown_keeps_the_full_named_reset_beyond_the_task_pause_cap() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let reset = agent_core::state::Timestamp::from_utc(at(0).as_utc() + time::Duration::days(10)).unwrap();
    let day_nine = agent_core::state::Timestamp::from_utc(at(0).as_utc() + time::Duration::days(9)).unwrap();
    let capped = agent_core::state::Timestamp::from_utc(at(0).as_utc() + time::Duration::days(8)).unwrap();
    let located = owner.locate(&task(1)).unwrap();
    owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: capped,
                reason: PauseReason::Quota,
                kind: agent_core::decide::refusal::Kind::Quota,
                evidence: String::new(),
            }),
            &RunEnd::QuotaExhausted { resets_at: Some(reset) },
            at(0),
        )
        .unwrap();

    assert_eq!(
        owner.parts.state.refused_until(&"claude-1".parse().unwrap()),
        Some(reset)
    );
    assert!(owner.parts.state.refused_at(&"claude-1".parse().unwrap(), day_nine));
    assert!(!owner.parts.state.refused_at(&"claude-1".parse().unwrap(), reset));
}

/// Captured structured fields of refusal decisions, shared with the tracing layer.
#[derive(Clone, Default)]
struct Decisions(std::sync::Arc<std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Decisions {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// Fields of one event, preserving the values the subscriber receives.
        #[derive(Default)]
        struct Fields(std::collections::BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.0.get("decision").map(String::as_str) == Some("limit") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

#[tokio::test]
async fn refusal_decisions_emit_pause_and_change_agent_log_records() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    use tracing_subscriber::layer::SubscriberExt;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    let decisions = Decisions::default();
    let subscriber = tracing_subscriber::registry().with(decisions.clone());
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..2 {
            owner
                .keep_refusal(
                    &task(1),
                    &located,
                    &Settled::Paused(Pause {
                        until: at(10),
                        reason: PauseReason::RateLimit,
                        kind: agent_core::decide::refusal::Kind::RateLimit,
                        evidence: String::new(),
                    }),
                    &RunEnd::RateLimited,
                    at(0),
                )
                .unwrap();
        }
    });
    let records = decisions.0.lock().unwrap();
    let actual: Vec<_> = records
        .iter()
        .map(|record| {
            ["event", "decision", "result", "agent", "refusals", "return_at", "task"]
                .map(|key| record.get(key).cloned())
        })
        .collect();
    let expected: Vec<_> = [("pause", "1"), ("change_agent", "2")]
        .into_iter()
        .map(|(result, count)| {
            [
                "decision_taken".to_owned(),
                "limit".to_owned(),
                result.to_owned(),
                "claude-1".to_owned(),
                count.to_owned(),
                at(10).to_string(),
                task(1).to_string(),
            ]
            .map(Some)
        })
        .collect();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn failure_interruption_and_commit_cut_each_restart_the_refusal_sequence() {
    use super::commit_reminder::CommitOrder;
    use crate::daemon::control::Halt;
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    for path in ["failed", "interrupted", "stopped", "commit_cut"] {
        let mut state = solo_state();
        {
            let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            member.begin_run(run(1), at(0), None).unwrap();
        }
        state.record_limit_refusals(task(1), 1);
        let daemon = Daemon::new(&state, None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        daemon.clock.advance(time::Duration::seconds(1));
        match path {
            "failed" => owner
                .failed(&task(1), "a process could not finish".to_owned())
                .await
                .unwrap(),
            "interrupted" => owner.interrupted(&task(1), None).await.unwrap(),
            "stopped" => {
                owner.halts.insert(task(1), Halt::Stop);
                owner.interrupted(&task(1), None).await.unwrap();
            }
            "commit_cut" => {
                owner.commit_cuts.insert(task(1), CommitOrder { lines: 10, minutes: 1 });
                owner.interrupted(&task(1), None).await.unwrap();
            }
            _ => panic!("table lists the four daemon paths"),
        }
        assert_eq!(owner.parts.state.limit_refusals(&task(1)), 0, "{path}");
        let located = owner.locate(&task(1)).unwrap();
        owner
            .keep_refusal(
                &task(1),
                &located,
                &Settled::Paused(Pause {
                    until: at(10),
                    reason: PauseReason::RateLimit,
                    kind: agent_core::decide::refusal::Kind::RateLimit,
                    evidence: String::new(),
                }),
                &RunEnd::RateLimited,
                at(1),
            )
            .unwrap();
        assert_eq!(owner.parts.state.limit_refusals(&task(1)), 1, "{path}");
    }
}

#[tokio::test]
async fn keep_refusal_returns_some_when_the_rule_decides_to_change_agent() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let mut state = solo_state();
    // One prior refusal: the next one with retries=1 triggers ChangeAgent.
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    // Add an agent of another provider so keep_refusal can actually change agents.
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.codex-1]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap();

    assert!(
        result.is_some(),
        "keep_refusal should return Some when ChangeAgent is decided (retries=1, this is the second refusal)"
    );
}

/// A solo task whose agent is refused after its retries is handed over to a free agent of another provider,
/// and the task is queued for the new agent.
#[tokio::test]
async fn refused_solo_task_is_handed_over_to_a_free_agent_of_another_provider() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let mut state = solo_state();
    // One prior refusal triggers ChangeAgent (retries=1).
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    // Write a full config with a replacement agent of a different provider.
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.codex-1]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"codex-1\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .expect("ChangeAgent should pick a free agent");

    assert_eq!(result.status, TaskStatus::Queued);
    match &result.notice {
        Notice::AgentChanged {
            refused_agent,
            new_agent,
            ..
        } => {
            assert_eq!(refused_agent.as_str(), "claude-1");
            assert_eq!(new_agent.as_str(), "codex-1");
        }
        other => panic!("expected AgentChanged notice, got {other:?}"),
    }
    // The task now belongs to the new agent.
    let found = owner.parts.state.find_task(&task(1)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-1");
}

/// Overwrites the daemon's config file with `toml`.
fn write_config(daemon: &Daemon, toml: &str) {
    std::fs::write(daemon.home.config_file(), toml).unwrap();
}

/// A coordinator (lead) whose agent is refused after its retries is taken over by a free investigator.
#[tokio::test]
async fn refused_coordinator_is_taken_over_by_a_free_investigator() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    // pair_state: task 1 is coordinator (claude-1), task 2 is member (claude-2).
    let mut state = pair_state();
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.claude-2]\ncli = \"claude\"\n\
         [investigators.inv-2]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"claude-2\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"inv-2\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .expect("ChangeAgent should pick a free investigator");

    assert_eq!(result.status, TaskStatus::Queued);
    match &result.notice {
        Notice::AgentChanged {
            refused_agent,
            new_agent,
            ..
        } => {
            assert_eq!(refused_agent.as_str(), "claude-1");
            assert_eq!(new_agent.as_str(), "inv-2");
        }
        other => panic!("expected AgentChanged notice, got {other:?}"),
    }
}

/// When no agent of another provider is free, the task stays paused until one is.
#[tokio::test]
async fn no_free_agent_pauses_the_task_until_first_candidate_returns() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let mut state = solo_state();
    state.record_limit_refusals(task(1), 1);
    // Keep the replacement agent refused so no one is free.
    state.keep_refused_until("codex-1".parse().unwrap(), at(50));
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.codex-1]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"codex-1\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .expect("NoneFree still returns Some(RefusalHandled)");

    assert_eq!(result.status, TaskStatus::Paused);
    match result.notice {
        Notice::NoFreeAgent { refused_agent, .. } => {
            assert_eq!(refused_agent.as_str(), "claude-1");
        }
        other => panic!("expected NoFreeAgent notice, got {other:?}"),
    }
    // The task still belongs to its original agent (no takeover).
    let found = owner.parts.state.find_task(&task(1)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-1");
    // A wake was set for the earliest return.
    assert!(owner.wakes.contains_key(&task(1)));
}

/// A quota reset 134 hours in the future triggers `ChangeAgent` on the first refusal.
#[tokio::test]
async fn quota_of_many_hours_changes_agent_at_once() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.codex-1]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"codex-1\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    // Quota that resets far in the future: the wait_limit of the rule is exceeded at once.
    let far = agent_core::state::Timestamp::from_utc(at(0).as_utc() + time::Duration::hours(134)).unwrap();
    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::Quota,
                kind: agent_core::decide::refusal::Kind::Quota,
                evidence: String::new(),
            }),
            &RunEnd::QuotaExhausted { resets_at: Some(far) },
            at(0),
        )
        .unwrap()
        .expect("134h quota should trigger ChangeAgent on first refusal");

    assert_eq!(result.status, TaskStatus::Queued);
    match &result.notice {
        Notice::AgentChanged {
            refused_agent,
            new_agent,
            ..
        } => {
            assert_eq!(refused_agent.as_str(), "claude-1");
            assert_eq!(new_agent.as_str(), "codex-1");
        }
        other => panic!("expected AgentChanged notice, got {other:?}"),
    }
}

/// A pause whose retries keep the agent returns `None` — no notice, no takeover.
#[tokio::test]
async fn pause_and_retry_without_change_agent_returns_none_and_no_notice() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let mut state = solo_state();
    // Zero prior refusals with retries=1: the rule says to pause and retry, not change agent.
    state.record_limit_refusals(task(1), 0);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap();

    assert!(
        result.is_none(),
        "a pause with remaining retries should not trigger ChangeAgent"
    );
    // The task still belongs to its original agent.
    let found = owner.parts.state.find_task(&task(1)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-1");
}

/// When `keep_refusal` returns `Some`, the `RefusalHandled` carries exactly one notice.
#[tokio::test]
async fn a_single_keep_refusal_result_carries_one_notice_only() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};

    let mut state = solo_state();
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.codex-1]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"codex-1\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let handled = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .expect("ChangeAgent should produce RefusalHandled");

    // The RefusalHandled has status and notice — no extra side effects.
    assert_eq!(handled.status, TaskStatus::Queued);
    // A single AgentChanged notice is exactly what ChangeAgent produces.
    assert!(
        matches!(handled.notice, Notice::AgentChanged { .. }),
        "a tomaover produces exactly one AgentChanged notice"
    );
}

/// A state written before the `ChangeAgent` feature loads and follows the rule: a task with one refusal
/// triggers `ChangeAgent` when `keep_refusal` sees another rate-limited end.
#[tokio::test]
async fn old_state_with_a_refused_task_follows_the_change_agent_rule() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    use agent_core::state::State;

    // The fixture has one limit_refusal recorded for task 1.
    let state = State::from_json(include_str!(
        "../../../../agent-core/tests/fixtures/state-before-change-agent.json"
    ))
    .expect("old state fixture loads");

    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\n\
         [agents.codex-1]\ncli = \"codex\"\n\
         [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"codex-1\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .expect("old state with one refusal should trigger ChangeAgent");

    assert_eq!(result.status, TaskStatus::Queued);
    match &result.notice {
        Notice::AgentChanged {
            refused_agent,
            new_agent,
            ..
        } => {
            assert_eq!(refused_agent.as_str(), "claude-1");
            assert_eq!(new_agent.as_str(), "codex-1");
        }
        other => panic!("expected AgentChanged notice, got {other:?}"),
    }
}

#[tokio::test]
async fn refusal_waiting_member_takes_first_returned_agent_before_its_own_wake() {
    let mut state = pair_state();
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.begin_run(run(1), at(0), None).unwrap();
        member.end_run(at(1), RunEnd::RateLimited).unwrap();
        member.transition(TaskStatus::Paused).unwrap();
    }
    state.record_limit_refusals(task(2), 2);
    state.keep_refused_until("claude-2".parse().unwrap(), at(100));
    state.keep_refused_until("codex-1".parse().unwrap(), at(50));
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        r#"[agents.claude-1]
cli = "claude"
[agents.claude-2]
cli = "claude"
        [agents.codex-1]
cli = "codex"
[tiers]
normal = ["claude-1", "claude-2", "codex-1"]
        [binaries]
claude = "fake"
codex = "fake"
[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#,
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.wakes.insert(task(2), at(100));
    let before = owner.parts.state.find_task(&task(2)).unwrap().member.clone();
    daemon.clock.advance(time::Duration::seconds(50));

    owner.wake_due().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-1");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert_eq!(found.member.task(), before.task());
    assert_eq!(found.member.runs(), before.runs());
    assert_eq!(found.member.past_holders().len(), 1);
    assert!(!owner.wakes.contains_key(&task(2)));
    // Rechecking must not count the already-ended run twice.
    assert_eq!(owner.parts.state.limit_refusals(&task(2)), 2);
}

#[tokio::test]
async fn refusal_wait_never_outlasts_the_original_agents_return() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    let mut state = solo_state();
    state.record_limit_refusals(task(1), 1);
    state.keep_refused_until("codex-1".parse().unwrap(), at(50));
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        r#"[agents.claude-1]
cli = "claude"
[agents.codex-1]
cli = "codex"
        [tiers]
normal = ["claude-1", "codex-1"]
[binaries]
claude = "fake"
codex = "fake"
        [repos.team-agents]
base_branch = "main"
gate = ["true"]
"#,
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let handled = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(10),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .unwrap();

    assert_eq!(handled.status, TaskStatus::Paused);
    assert_eq!(owner.wakes.get(&task(1)), Some(&at(10)));
}

#[tokio::test]
async fn refusal_lead_uses_configured_investigator_priority() {
    refusal_candidate_case("priority").await;
}

#[tokio::test]
async fn refusal_member_never_uses_a_worker_from_the_replacement_list() {
    refusal_candidate_case("worker").await;
}

#[tokio::test]
async fn refusal_candidate_with_remaining_run_capacity_is_available() {
    refusal_candidate_case("capacity").await;
}

#[tokio::test]
async fn refusal_of_an_investigator_skips_its_actual_provider() {
    refusal_candidate_case("provider").await;
}

/// Exercises configuration-to-candidate conversion through the refusal boundary.
async fn refusal_candidate_case(case: &str) {
    use crate::daemon::settle::Settled;
    use crate::fixtures::{member, normal, repo};
    use agent_core::decide::outcome::{Pause, PauseReason};
    use agent_core::state::{Crew, MergeMode, TaskListText, Team};

    let mut state = if case == "capacity" { solo_state() } else { pair_state() };
    let (number, replacements, expected) = match case {
        "priority" => (1, "\"inv-b\", \"inv-a\"", "inv-b"),
        "worker" => (2, "\"worker-1\", \"codex-1\"", "codex-1"),
        "capacity" => {
            let mut busy = member(3, normal("codex-1"));
            busy.transition(TaskStatus::Running).unwrap();
            busy.begin_run(run(3), at(0), None).unwrap();
            state
                .insert_team(Team::new(
                    team_id(1),
                    repo(),
                    at(0),
                    MergeMode::Autopilot,
                    TaskListText::new("Other work.".to_owned()).unwrap(),
                    Crew::solo(busy).unwrap(),
                ))
                .unwrap();
            (1, "\"codex-1\"", "codex-1")
        }
        "provider" => {
            state
                .hand_over_task(&task(1), crate::fixtures::investigator("inv-a"), at(0))
                .unwrap();
            (1, "\"inv-b\", \"inv-c\"", "inv-c")
        }
        _ => panic!("unknown case"),
    };
    state.record_limit_refusals(task(number), 1);
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        &format!(
            r#"
[agents.claude-1]
cli = "claude"
[agents.claude-2]
cli = "claude"
[agents.codex-1]
cli = "codex"
[agents.worker-1]
cli = "codex"
[investigators.inv-a]
cli = "codex"
[investigators.inv-b]
cli = "codex"
[investigators.inv-c]
cli = "opencode"
model = "openrouter/example"
[tiers]
normal = ["claude-1", "claude-2", "codex-1"]
workers = ["worker-1"]
[limits]
runs_per_agent = 2
[replacement]
agents = [{replacements}]
replacements = 3
[binaries]
claude = "fake"
codex = "fake"
opencode = "fake"
[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#
        ),
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(number)).unwrap();
    let handled = owner
        .keep_refusal(
            &task(number),
            &located,
            &Settled::Paused(Pause {
                until: at(100),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .unwrap();
    assert_eq!(handled.status, TaskStatus::Queued);
    let member = owner.parts.state.find_task(&task(number)).unwrap().member;
    assert_eq!(member.agent().name(), expected);
}

#[tokio::test]
async fn refusal_upgrade_rechecks_a_pre_change_paused_quota_without_a_counter() {
    let state = agent_core::state::State::from_json(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../agent-core/tests/fixtures/state-before-refusal-takeover-paused.json"
    )))
    .unwrap();
    let task_id = state.teams()[0].crew().roster()[0].1.task().clone();
    assert_eq!(state.limit_refusals(&task_id), 0);
    let before = state.find_task(&task_id).unwrap().member.clone();
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        r#"
[agents.claude-1]
cli = "claude"
[agents.codex-1]
cli = "codex"
[tiers]
normal = ["claude-1", "codex-1"]
[binaries]
claude = "fake"
codex = "fake"
[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#,
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(2));
    owner.recover().await.unwrap();
    owner.wake_due().await.unwrap();
    let member = owner.parts.state.find_task(&task_id).unwrap().member;
    assert_eq!(member.agent().name(), "codex-1");
    assert_eq!(member.status(), TaskStatus::Queued);
    assert_eq!(member.runs(), before.runs());
    assert_eq!(member.bus_agent(), before.bus_agent());
}

#[tokio::test]
async fn refusal_with_only_the_same_provider_returns_the_wait_notice() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    let mut state = solo_state();
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    let handled = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(100),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap();
    assert!(matches!(
        handled,
        Some(super::RefusalHandled {
            status: TaskStatus::Paused,
            notice: Notice::NoFreeAgent { .. }
        })
    ));
}

#[tokio::test]
async fn refusal_reviewer_settlement_leaves_replacement_to_the_review_round() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    use agent_core::kinds::Role;
    let mut state = solo_state();
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut located = owner.locate(&task(1)).unwrap();
    located.role = Role::Reviewer;
    let handled = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(100),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap();
    assert!(
        handled.is_none(),
        "review rounds own their wait and replacement notices"
    );
    assert_eq!(owner.parts.state.limit_refusals(&task(1)), 2);
    assert_eq!(
        owner.parts.state.refused_until(&"claude-1".parse().unwrap()),
        Some(at(100))
    );
}

#[tokio::test]
async fn refusal_wait_notice_names_the_full_quota_reset_instead_of_the_earlier_wake() {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    let reset = at(134 * 3600);
    let handled = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(3600),
                reason: PauseReason::Quota,
                kind: agent_core::decide::refusal::Kind::Quota,
                evidence: String::new(),
            }),
            &RunEnd::QuotaExhausted { resets_at: Some(reset) },
            at(0),
        )
        .unwrap()
        .unwrap();
    match handled.notice {
        Notice::NoFreeAgent { return_at, .. } => assert_eq!(return_at, reset),
        other => panic!("expected no-free-agent notice, got {other:?}"),
    }
    assert_eq!(owner.wakes.get(&task(1)), Some(&at(3600)));
}

#[tokio::test]
async fn refusal_wake_recheck_discards_a_removed_tasks_deadline() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.wakes.insert(task(59), at(0));
    owner.wake_due().await.unwrap();
    assert_eq!(owner.wakes.get(&task(59)), None);
}

#[tokio::test]
async fn refusal_investigator_solo_waits_when_only_lower_tier_is_free() {
    refusal_investigator_holder_waits(solo_state(), 1).await;
}

#[tokio::test]
async fn refusal_investigator_member_waits_when_only_lower_tier_is_free() {
    refusal_investigator_holder_waits(pair_state(), 2).await;
}

/// Verifies that refusal takeover preserves the current holder's capability tier.
async fn refusal_investigator_holder_waits(mut state: agent_core::state::State, number: u32) {
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    state
        .hand_over_task(&task(number), crate::fixtures::investigator("inv-a"), at(0))
        .unwrap();
    state.record_limit_refusals(task(number), 1);
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        r#"
[agents.claude-1]
cli = "claude"
[agents.claude-2]
cli = "claude"
[agents.codex-1]
cli = "codex"
[investigators.inv-a]
cli = "claude"
[tiers]
normal = ["claude-1", "claude-2", "codex-1"]
[replacement]
agents = ["codex-1"]
replacements = 3
[binaries]
claude = "fake"
codex = "fake"
[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#,
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(number)).unwrap();
    let result = owner.keep_refusal(
        &task(number),
        &located,
        &Settled::Paused(Pause {
            until: at(100),
            reason: PauseReason::RateLimit,
            kind: agent_core::decide::refusal::Kind::RateLimit,
            evidence: String::new(),
        }),
        &RunEnd::RateLimited,
        at(0),
    );
    let handled = result.expect("a lower-tier candidate must be skipped").unwrap();
    assert_eq!(handled.status, TaskStatus::Paused);
    assert!(matches!(handled.notice, Notice::NoFreeAgent { .. }));
    let member = owner.parts.state.find_task(&task(number)).unwrap().member;
    assert_eq!(member.agent().name(), "inv-a");
}

#[tokio::test]
async fn refusal_replacement_counts_active_pool_runs_against_capacity() {
    use crate::daemon::owner::teams::Served;
    use crate::daemon::settle::Settled;
    use agent_core::decide::outcome::{Pause, PauseReason};
    use agent_runtime::agentbus::RequestId;
    use std::num::NonZeroU64;

    let mut state = solo_state();
    state.record_limit_refusals(task(1), 1);
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        r#"
[agents.claude-1]
cli = "claude"
[agents.codex-1]
cli = "codex"
[tiers]
normal = ["claude-1", "codex-1"]
[limits]
runs_per_agent = 1
[replacement]
agents = ["codex-1"]
replacements = 3
[binaries]
claude = "fake"
codex = "fake"
[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#,
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.serving.insert(
        task(4),
        Served {
            request: RequestId::new(NonZeroU64::new(1).unwrap()),
            requester: "claude-1".parse().unwrap(),
            requester_task: task(1),
            worker: "codex-1".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );
    let located = owner.locate(&task(1)).unwrap();
    let handled = owner
        .keep_refusal(
            &task(1),
            &located,
            &Settled::Paused(Pause {
                until: at(100),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: String::new(),
            }),
            &RunEnd::RateLimited,
            at(0),
        )
        .unwrap()
        .unwrap();
    assert_eq!(handled.status, TaskStatus::Paused);
    assert!(matches!(handled.notice, Notice::NoFreeAgent { .. }));
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-1"
    );
}

#[tokio::test]
async fn a_restart_forgets_the_refusals_of_names_the_configuration_no_longer_has() {
    let mut state = solo_state();
    state.keep_refused_until("claude-2".parse().unwrap(), at(10_000));
    state.keep_refused_until("inv-1".parse().unwrap(), at(10_000));
    state.keep_refused_until("codex-1".parse().unwrap(), at(10_000));
    state.keep_refused_until("inv-astra".parse().unwrap(), at(10_000));
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.recover().await.unwrap();

    let kept: Vec<String> = owner
        .parts
        .state
        .refusals_at(at(0))
        .into_iter()
        .map(|(agent, _)| agent.to_string())
        .collect();
    assert_eq!(kept, ["claude-2", "inv-1"]);
}
