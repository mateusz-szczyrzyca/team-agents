//! Regression and specification tests for handing over queued tasks whose account is held or paused past
//! `[replacement] limit_wait_minutes`.

use agent_core::config::AccountName;
use agent_core::decide::limit::Limit;
use agent_core::ids::TaskId;
use agent_core::state::{AccountPause, Choice, Crew, Member, MergeMode, State, TaskListText, Team, TeamMembers};
use agent_core::state::{StageCheckOutcome, StartHold, StartHoldCheck};
use agent_core::status::TaskStatus;
use tokio::sync::mpsc;

use super::fixture::{Daemon, pair_state};
use crate::daemon::notifier::Delivery;
use crate::fixtures::{at, member, normal, repo, task, team_id, worker};

/// Two days in seconds: well past the default 60-minute `limit_wait_minutes`.
const TWO_DAYS: u32 = 2 * 24 * 60 * 60;

/// Thirty minutes in seconds: within the default 60-minute `limit_wait_minutes`.
const THIRTY_MINUTES: u32 = 30 * 60;

/// Moves `task_id` from `Queued` to `Waiting` so `start_queued` leaves it alone while testing a sibling task.
fn put_to_sleep(state: &mut State, task_id: &TaskId) {
    let (_, mut member) = state.find_task_mut(task_id).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
}

/// Records an account hold on `account` until `until`.
fn hold_account(state: &mut State, account: &str, until: agent_core::state::Timestamp) {
    let account: AccountName = account.parse().unwrap();
    state.record_account_hold(account, Some(until));
}

/// Records an account pause on `account` until `until`.
fn pause_account(state: &mut State, account: &str, until: agent_core::state::Timestamp) {
    let account: AccountName = account.parse().unwrap();
    state.record_account_pause(
        account,
        Some(AccountPause {
            until,
            reason: Limit::RateLimit,
        }),
    );
}

/// Writes `toml` as the daemon's configuration file.
fn write_config(daemon: &Daemon, toml: &str) {
    std::fs::write(daemon.home.config_file(), toml).unwrap();
}

/// Replaces `owner`'s notification sender with a test channel so notices can be inspected directly.
fn capture_notices(owner: &mut super::Owner) -> mpsc::Receiver<Delivery> {
    let (tx, rx) = mpsc::channel(16);
    owner.parts.notices = tx;
    rx
}

/// Standard team configuration where `claude-1` and `claude-2` share `held-acct`, while `codex-free` and `codex-inv`
/// belong to `free-acct`.
fn held_team_config(replacement_agents: &str) -> String {
    format!(
        "[agents.claude-1]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.claude-2]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.codex-free]\ncli = \"codex\"\naccount = \"free-acct\"\n\
         [investigators.codex-inv]\ncli = \"codex\"\naccount = \"free-acct\"\n\
         [accounts.held-acct]\nowner = \"claude\"\nhold_at = 0.5\n\
         [accounts.free-acct]\nowner = \"codex\"\nhold_at = 0.5\n\
         [tiers]\nnormal = [\"claude-1\", \"claude-2\", \"codex-free\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [{replacement_agents}]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n"
    )
}

#[tokio::test]
async fn a_queued_member_of_an_account_held_for_days_goes_to_a_free_agent() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    daemon.scenario(2, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-free");
    assert!(
        matches!(found.member.status(), TaskStatus::Queued | TaskStatus::Running),
        "unexpected status: {:?}",
        found.member.status()
    );
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
    assert!(
        delivery.notification.body().contains("changed agent"),
        "unexpected notice body: {}",
        delivery.notification.body()
    );
    assert!(
        delivery.notification.body().contains("codex-free"),
        "unexpected notice body: {}",
        delivery.notification.body()
    );
}

#[tokio::test]
async fn a_queued_lead_of_a_held_account_goes_to_a_free_agent() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(2));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-inv\""));
    daemon.scenario(1, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(1)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-inv");
    assert!(
        matches!(found.member.status(), TaskStatus::Queued | TaskStatus::Running),
        "unexpected status: {:?}",
        found.member.status()
    );
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(1)));
    assert!(
        delivery.notification.body().contains("changed agent"),
        "unexpected notice body: {}",
        delivery.notification.body()
    );
    assert!(
        delivery.notification.body().contains("codex-inv"),
        "unexpected notice body: {}",
        delivery.notification.body()
    );
}

#[tokio::test]
async fn a_short_hold_keeps_the_task_waiting() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(THIRTY_MINUTES));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-2");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert!(
        deliveries.try_recv().is_err(),
        "no notice should be sent for a short hold"
    );
}

#[tokio::test]
async fn no_free_agent_leaves_the_task_queued_and_is_retried_after_ten_minutes() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    // Make `codex-free` temporarily unavailable at t=0, becoming free at t=120s (2 minutes).
    state.keep_refused_until("codex-free".parse().unwrap(), at(120));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    daemon.scenario(2, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    // First pass at t=0: no candidate is free.
    owner.start_queued().await.unwrap();
    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-2");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert!(!owner.wakes.contains_key(&task(2)));
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

    // Five minutes later: `codex-free` is now free, but the 10-minute retry cooldown prevents picking it.
    daemon.clock.advance(time::Duration::minutes(5));
    owner.start_queued().await.unwrap();
    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-2");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

    // Ten minutes after the first pass: retry fires and hands the task over to `codex-free`.
    daemon.clock.advance(time::Duration::minutes(5));
    owner.start_queued().await.unwrap();
    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-free");
    assert!(matches!(
        found.member.status(),
        TaskStatus::Queued | TaskStatus::Running
    ));
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
}

#[tokio::test]
async fn a_held_worker_task_is_not_handed_over() {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(3), normal("claude-2"))],
        workers: vec![Member::new(task(2), worker("claude-worker"))],
    })
    .unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    put_to_sleep(&mut state, &task(1));
    put_to_sleep(&mut state, &task(3));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.claude-2]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.claude-worker]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.codex-free]\ncli = \"codex\"\naccount = \"free-acct\"\n\
         [accounts.held-acct]\nowner = \"claude\"\nhold_at = 0.5\n\
         [accounts.free-acct]\nowner = \"codex\"\nhold_at = 0.5\n\
         [tiers]\nnormal = [\"claude-1\", \"claude-2\", \"codex-free\"]\nworkers = [\"claude-worker\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"codex-free\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-worker");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn a_candidate_of_the_same_held_account_is_never_picked() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    // `claude-codex` uses a different provider (`codex` vs `claude`) but shares the held account `held-acct`.
    write_config(
        &daemon,
        "[agents.claude-1]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.claude-2]\ncli = \"claude\"\naccount = \"held-acct\"\n\
         [agents.claude-codex]\ncli = \"codex\"\naccount = \"held-acct\"\n\
         [accounts.held-acct]\nowner = \"claude\"\nhold_at = 0.5\n\
         [tiers]\nnormal = [\"claude-1\", \"claude-2\", \"claude-codex\"]\n\
         [binaries]\nclaude = \"fake\"\ncodex = \"fake\"\n\
         [replacement]\nagents = [\"claude-codex\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-2");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn a_queued_member_of_an_account_paused_past_wait_limit_goes_to_a_free_agent() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    pause_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    daemon.scenario(2, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-free");
    assert!(matches!(
        found.member.status(),
        TaskStatus::Queued | TaskStatus::Running
    ));
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
}

#[tokio::test]
async fn a_paused_task_of_a_paused_account_is_untouched_by_start_queued() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Paused).unwrap();
    }
    pause_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-2");
    assert_eq!(found.member.status(), TaskStatus::Paused);
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn exhausted_replacements_keep_a_held_task_waiting() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    // Record one prior harness takeover onto `claude-3` (also on `held-acct`) so `replacements = 1` is exhausted.
    state
        .hand_over_task_as(&task(2), normal("claude-3"), Choice::Harness, at(0))
        .unwrap();
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    let config = held_team_config("\"codex-free\"")
        .replace(
            "[agents.claude-2]\ncli = \"claude\"\naccount = \"held-acct\"\n",
            "[agents.claude-2]\ncli = \"claude\"\naccount = \"held-acct\"\n\
             [agents.claude-3]\ncli = \"claude\"\naccount = \"held-acct\"\n",
        )
        .replace(
            "normal = [\"claude-1\", \"claude-2\", \"codex-free\"]",
            "normal = [\"claude-1\", \"claude-2\", \"claude-3\", \"codex-free\"]",
        )
        .replace(
            "[replacement]\nagents = [\"codex-free\"]\n",
            "[replacement]\nagents = [\"codex-free\"]\nreplacements = 1\n",
        );
    write_config(&daemon, &config);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-3");
    assert_eq!(found.member.status(), TaskStatus::Queued);
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn a_failing_held_handover_does_not_abort_the_rest_of_the_pass() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    // First entry names a task not present in state so `locate` fails; the second entry must still be handed over.
    let blocked = vec![
        (
            agent_core::decide::slot::Queued {
                task: task(59),
                team: team_id(0),
                agent: "claude-2".parse().unwrap(),
                tier: agent_core::kinds::Tier::Normal,
            },
            at(TWO_DAYS),
        ),
        (
            agent_core::decide::slot::Queued {
                task: task(2),
                team: team_id(0),
                agent: "claude-2".parse().unwrap(),
                tier: agent_core::kinds::Tier::Normal,
            },
            at(TWO_DAYS),
        ),
    ];

    let handed = owner.hand_over_held_tasks(blocked, at(0)).await.unwrap();

    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].task, task(2));
    assert_eq!(handed[0].agent.as_str(), "codex-free");
    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-free");
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
}

#[tokio::test]
async fn a_save_failure_during_held_handover_propagates_store_error() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    // Replace state.json with a directory so `save` fails with `OwnerError::Store`.
    let state_file = daemon.home.state_file();
    std::fs::remove_file(&state_file).unwrap();
    std::fs::create_dir(&state_file).unwrap();

    let err = owner
        .start_queued()
        .await
        .expect_err("a save failure during held handover must propagate");
    assert!(
        matches!(err, super::OwnerError::Store(_)),
        "expected Store error, got {err:?}"
    );
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn overlapping_short_hold_and_long_pause_hands_over_with_pause_expiry() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(THIRTY_MINUTES));
    pause_account(&mut state, "held-acct", at(TWO_DAYS));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    daemon.scenario(2, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-free");
    assert!(matches!(
        found.member.status(),
        TaskStatus::Queued | TaskStatus::Running
    ));
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
    let expected_end = owner.parts.zone.stamp_minute(at(TWO_DAYS));
    assert!(
        delivery.notification.body().contains(&expected_end),
        "expected later expiry {expected_end} in body:\n{}",
        delivery.notification.body()
    );
}

#[tokio::test]
async fn overlapping_long_hold_and_short_pause_hands_over_with_hold_expiry() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    pause_account(&mut state, "held-acct", at(THIRTY_MINUTES));
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    daemon.scenario(2, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "codex-free");
    assert!(matches!(
        found.member.status(),
        TaskStatus::Queued | TaskStatus::Running
    ));
    let delivery = deliveries.try_recv().expect("an AgentChanged notice was written");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
    let expected_end = owner.parts.zone.stamp_minute(at(TWO_DAYS));
    assert!(
        delivery.notification.body().contains(&expected_end),
        "expected later expiry {expected_end} in body:\n{}",
        delivery.notification.body()
    );
}

#[tokio::test]
async fn a_start_held_team_is_not_handed_over_when_its_account_is_held_for_days() {
    let mut state = pair_state();
    put_to_sleep(&mut state, &task(1));
    hold_account(&mut state, "held-acct", at(TWO_DAYS));
    state.team_mut(&team_id(0)).unwrap().record_start_hold(StartHold {
        checks: vec![StartHoldCheck {
            name: "board".parse().unwrap(),
            outcome: StageCheckOutcome::Failed,
        }],
        commit: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
        since: at(0),
        next_try: at(4 * TWO_DAYS),
    });
    let daemon = Daemon::new(&state, None);
    write_config(&daemon, &held_team_config("\"codex-free\""));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let _deliveries = capture_notices(&mut owner);

    owner.start_queued().await.unwrap();

    let found = owner.parts.state.find_task(&task(2)).unwrap();
    assert_eq!(found.member.agent().name(), "claude-2", "a held team keeps its agent");
    assert_eq!(
        found.member.status(),
        TaskStatus::Queued,
        "a held team's task starts no run"
    );
}
