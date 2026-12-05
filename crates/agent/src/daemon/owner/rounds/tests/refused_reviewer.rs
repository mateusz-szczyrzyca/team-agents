//! A reviewer its provider refuses, as a whole process: the daemon, the fake CLIs and investigators of another provider
//! (issues #234 and #233). The reviewers of the round are `inv-1` and `inv-2`, the first two by name; `inv-3` is a Claude
//! investigator like `inv-1`, and `inv-4` an `OpenCode` one that is not in the pass.

use std::path::Path;

use agent_core::ids::TaskId;
use agent_core::state::{ItemPhase, MergeMode, Review, State};
use agent_core::status::TaskStatus;

use rand::SeedableRng;

use super::rig::{ONE, Rig, investigator, normal};

/// Makes the investigators `names` of `rig` `OpenCode` ones: their runs go to the same stand-in CLI, and their provider is
/// `opencode`, which no Claude investigator shares.
fn with_opencode_investigators(rig: &Rig, names: &[&str]) {
    let path = rig.home.config_file();
    let mut config = std::fs::read_to_string(&path).unwrap();
    for name in names {
        let claude = format!("[investigators.{name}]\ncli = \"claude\"");
        assert!(config.contains(&claude), "{config}");
        config = config.replace(&claude, &format!("[investigators.{name}]\ncli = \"opencode\""));
    }
    let stand_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team-cli.sh");
    let config = config.replace(
        "[binaries]\n",
        &format!("[binaries]\nopencode = \"{}\"\n", stand_in.display()),
    );
    std::fs::write(path, config).unwrap();
}

/// Makes the patience of a reviewer and a quota pause far longer than the test: the refusal rule alone changes the
/// reviewer, and the pause lasts until the test moves the clock on.
fn slow_patience_and_long_quota_pause(rig: &Rig) {
    let path = rig.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    assert!(config.contains("[review]\n"), "{config}");
    let config = config.replace("[review]\n", "[review]\nreplace_after_minutes = 100000\n");
    std::fs::write(path, format!("{config}[limits]\nquota_pause_minutes = 600\n")).unwrap();
}

/// The reviews of the item in review of the only team of `state`; none when no item is in review.
fn reviews(state: &State) -> Vec<Review> {
    state
        .teams()
        .first()
        .and_then(|team| {
            team.items().iter().find_map(|item| match item.phase() {
                ItemPhase::InReview { reviews, .. } => Some(reviews.clone()),
                _ => None,
            })
        })
        .unwrap_or_default()
}

/// The names of the reviewers of the review pass in `state`, in the order asked.
fn reviewer_names(state: &State) -> Vec<String> {
    reviews(state)
        .iter()
        .map(|review| review.reviewer.as_str().to_owned())
        .collect()
}

/// The task of the review that `agent` gives in `state`, when it gives one.
fn review_task_of(state: &State, agent: &str) -> Option<TaskId> {
    reviews(state)
        .into_iter()
        .find(|review| review.reviewer.as_str() == agent)
        .map(|review| review.task)
}

/// Whether the reviewer `agent` of the only team of `state` is paused by its provider.
fn reviewer_paused(state: &State, agent: &str) -> bool {
    state.teams().first().is_some_and(|team| {
        team.reviewers()
            .iter()
            .any(|member| member.status() == TaskStatus::Paused && member.agent().name() == agent)
    })
}

/// Whether GitHub got a review of the pull request whose body names `agent` as its reviewer.
fn review_posted_by(rig: &Rig, agent: &str) -> bool {
    let needle = format!("### Review by `{agent}`");
    rig.github
        .requests()
        .iter()
        .any(|seen| seen.method == "POST" && seen.target.ends_with("/reviews") && seen.body.contains(&needle))
}

#[tokio::test]
async fn a_reviewer_refused_on_every_run_is_replaced_by_an_investigator_of_another_provider() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2", "inv-4"]);
    slow_patience_and_long_quota_pause(&rig);
    // Seeded RNG so the initial reviewer selection is deterministic (finding 19
    // randomised multi-slot ties, and this test needs inv-1 among the first two).
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let paused = rig
        .state_where("the reviewer inv-1 paused by its quota", |state| {
            reviewer_paused(state, "inv-1")
        })
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();
    assert_eq!(rig.runs(&refused), 1);

    // The pause ends with the clock: the retry is refused too, and the refusal rule changes the agent of the review.
    rig.advance_history_days(1);
    let replaced = rig
        .state_where("the review of inv-1 given to inv-4", |state| {
            let names = reviewer_names(state);
            names.iter().any(|name| name == "inv-4") && !names.iter().any(|name| name == "inv-1")
        })
        .await;
    assert_eq!(rig.runs(&refused), 2, "one retry, then the change of agent");
    assert!(!reviewer_names(&replaced).iter().any(|name| name == "inv-3"));
    let replacement = review_task_of(&replaced, "inv-4").unwrap();

    let merged = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    assert_eq!(rig.runs(&replacement), 1, "the replacement reviews once");
    assert!(
        merged.teams()[0]
            .items()
            .iter()
            .all(|item| matches!(item.phase(), ItemPhase::Done { .. }))
    );
}

#[tokio::test]
async fn a_reviewer_refused_once_keeps_its_review_after_a_good_retry() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota,done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2", "inv-4"]);
    slow_patience_and_long_quota_pause(&rig);
    // Seeded RNG so the initial reviewer selection is deterministic (finding 19
    // randomised multi-slot ties, and this test needs inv-1 among the first two).
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let paused = rig
        .state_where("the reviewer inv-1 paused by its quota", |state| {
            reviewer_paused(state, "inv-1")
        })
        .await;
    assert_eq!(reviewer_names(&paused), ["inv-1", "inv-2"]);
    let task = review_task_of(&paused, "inv-1").unwrap();
    rig.advance_history_days(1);

    let merged = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    assert_eq!(rig.runs(&task), 2, "one refusal, then the good retry");
    assert!(
        review_posted_by(&rig, "inv-1"),
        "the retained reviewer's review is posted"
    );
    assert!(
        !review_posted_by(&rig, "inv-4"),
        "no investigator of another provider is asked"
    );
    assert!(
        merged.teams()[0]
            .items()
            .iter()
            .all(|item| matches!(item.phase(), ItemPhase::Done { .. }))
    );
}

#[tokio::test]
async fn a_refused_reviewer_waits_and_the_human_is_told_once_when_no_investigator_of_another_provider_is_free() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2"]);
    slow_patience_and_long_quota_pause(&rig);
    // Seeded RNG so the initial reviewer selection is deterministic (finding 19
    // randomised multi-slot ties, and this test needs inv-1 among the first two).
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let paused = rig
        .state_where("the reviewer inv-1 paused by its quota", |state| {
            reviewer_paused(state, "inv-1")
        })
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();
    rig.advance_history_days(1);

    let told = rig.notification_with("inv-1 waits for its provider").await;
    assert!(told.contains("no investigator of another provider is free"), "{told}");
    let state = rig.state();
    assert_eq!(
        reviewer_names(&state),
        ["inv-1", "inv-2"],
        "inv-3 shares the provider, so it is not asked"
    );
    assert_eq!(rig.runs(&refused), 2, "one retry, then the wait");
    let tellings = rig
        .notifications()
        .iter()
        .filter(|text| text.contains("inv-1 waits for its provider"))
        .count();
    rig.stop().await.unwrap();
    assert_eq!(tellings, 1);
}

// Rule: the human is told once that a refused reviewer waits, also when the daemon restarts while it waits (review of
// #273, finding 2).
#[tokio::test]
async fn a_restart_of_the_daemon_does_not_tell_again_that_a_refused_reviewer_waits() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2"]);
    slow_patience_and_long_quota_pause(&rig);
    // Seeded RNG so the initial reviewer selection is deterministic (finding 19
    // randomised multi-slot ties, and this test needs inv-1 among the first two).
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let paused = rig
        .state_where("the reviewer inv-1 paused by its quota", |state| {
            reviewer_paused(state, "inv-1")
        })
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();
    rig.advance_history_days(1);
    rig.notification_with("inv-1 waits for its provider").await;
    rig.stop().await.unwrap();

    // After restart activity records make the selection deterministic; the seed is still
    // explicit for reproducibility.
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    // The pause of the second refusal ends: the third run of inv-1 is refused as well, and the review still waits.
    rig.advance_history_days(1);
    rig.wait_for("the third run of inv-1", || rig.runs(&refused) >= 3).await;
    rig.state_where("the reviewer inv-1 paused again", |state| {
        reviewer_paused(state, "inv-1")
    })
    .await;
    rig.stop().await.unwrap();

    let tellings = rig
        .notifications()
        .iter()
        .filter(|text| text.contains("inv-1 waits for its provider"))
        .count();
    assert_eq!(tellings, 1);
}

#[tokio::test]
async fn the_human_is_told_once_that_a_refused_reviewer_was_replaced() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2", "inv-4"]);
    slow_patience_and_long_quota_pause(&rig);
    // Seeded RNG so the initial reviewer selection is deterministic (finding 19
    // randomised multi-slot ties, and this test needs inv-1 among the first two).
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("the reviewer inv-1 paused by its quota", |state| {
        reviewer_paused(state, "inv-1")
    })
    .await;
    rig.advance_history_days(1);

    let told = rig.notification_with("inv-4 reviews pull request").await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let tellings = rig
        .notifications()
        .iter()
        .filter(|text| text.contains("inv-1 was refused by its provider"))
        .count();
    rig.stop().await.unwrap();
    assert!(told.contains("the provider claude refused inv-1"), "{told}");
    assert_eq!(tellings, 1);
}

#[tokio::test]
async fn a_held_account_reviewer_is_replaced_without_retrying_on_the_same_provider() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        1,
        false,
    )
    .await;
    rig.pin_turn_limit_clock();
    with_opencode_investigators(&rig, &["inv-2", "inv-4"]);
    slow_patience_and_long_quota_pause(&rig);
    let path = rig.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let header = "[investigators.inv-1]\n";
    assert!(config.contains(header));
    let config = config.replace(header, &format!("{header}account = \"review-account\"\n"));
    std::fs::write(
        path,
        format!("{config}\n[accounts.review-account]\nowner = \"inv\"\nhold_at = 0.5\n"),
    )
    .unwrap();
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let paused = rig
        .state_where("the first quota refusal", |state| reviewer_paused(state, "inv-1"))
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();
    assert_eq!(rig.runs(&refused), 1);
    let member = paused.find_task(&refused).unwrap().member;
    assert!(matches!(
        member.runs().last().unwrap().state(),
        agent_core::state::RunState::Ended {
            end: agent_core::state::RunEnd::QuotaExhausted { resets_at: None },
            ..
        }
    ));
    rig.stop().await.unwrap();

    // Persist the account hold as a limit reading would while the first run was going.
    let mut state = rig.state();
    let now = agent_core::ids::Clock::now(rig.clock_of());
    let until = agent_core::state::Timestamp::from_utc(now + time::Duration::days(5)).unwrap();
    let account = "review-account".parse().unwrap();
    state.record_account_hold(account, Some(until));
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    let replaced = tokio::time::timeout(
        super::rig::PATIENCE,
        rig.state_where("the held account's review assigned to another provider", |state| {
            let names = reviewer_names(state);
            names.iter().any(|name| name == "inv-4") && !names.iter().any(|name| name == "inv-1")
        }),
    )
    .await
    .expect("a held account reviewer is replaced without waiting for its quota pause");
    rig.stop().await.unwrap();
    assert_eq!(rig.runs(&refused), 1);
    assert!(!reviewer_names(&replaced).iter().any(|name| name == "inv-3"));
}

/// Starts a rig whose reviewer `inv-1` runs on the account `review-account` and is paused by a quota refusal with no
/// reset, with the investigators `investigators` and the `OpenCode` ones `opencode`; stops it and returns the rig, the
/// task of `inv-1`'s review and the state with an account hold of five days recorded, not yet saved.
async fn held_reviewer(
    investigators: &[super::rig::Agent],
    opencode: &[&str],
) -> (Rig, TaskId, State, agent_core::state::Timestamp) {
    let mut agents = vec![normal("claude-1", "work")];
    agents.extend_from_slice(investigators);
    let mut rig = Rig::new(&agents, 1, false).await;
    rig.pin_turn_limit_clock();
    with_opencode_investigators(&rig, opencode);
    slow_patience_and_long_quota_pause(&rig);
    let path = rig.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let header = "[investigators.inv-1]\n";
    assert!(config.contains(header));
    let config = config.replace(header, &format!("{header}account = \"review-account\"\n"));
    std::fs::write(
        path,
        format!("{config}\n[accounts.review-account]\nowner = \"inv\"\nhold_at = 0.5\n"),
    )
    .unwrap();
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let paused = rig
        .state_where("the first quota refusal", |state| reviewer_paused(state, "inv-1"))
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();
    rig.stop().await.unwrap();
    assert_eq!(rig.runs(&refused), 1);

    let mut state = rig.state();
    let now = agent_core::ids::Clock::now(rig.clock_of());
    let until = agent_core::state::Timestamp::from_utc(now + time::Duration::days(5)).unwrap();
    state.record_account_hold("review-account".parse().unwrap(), Some(until));
    (rig, refused, state, until)
}

#[tokio::test]
async fn the_human_is_told_until_when_a_held_account_reviewer_gets_no_new_work() {
    let (mut rig, refused, state, until) = held_reviewer(
        &[
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        &["inv-2", "inv-4"],
    )
    .await;
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;

    let told = rig.notification_with("inv-4 reviews pull request").await;
    rig.stop().await.unwrap();
    let hold_end = agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC).stamp_minute(until);
    assert!(told.contains("the provider claude refused inv-1"), "{told}");
    assert!(told.contains(&format!("gets no new work until {hold_end}")), "{told}");
    assert_eq!(rig.runs(&refused), 1);
}

#[tokio::test]
async fn a_held_account_reviewer_waits_when_only_an_investigator_of_its_provider_is_free() {
    let (mut rig, refused, state, _) = held_reviewer(
        &[
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        &["inv-2"],
    )
    .await;
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;

    rig.notification_with("inv-1 waits for its provider").await;
    let waiting = rig.state();
    rig.stop().await.unwrap();
    let names = reviewer_names(&waiting);
    assert!(names.iter().any(|name| name == "inv-1"), "{names:?}");
    assert!(!names.iter().any(|name| name == "inv-3"), "{names:?}");
    assert_eq!(rig.runs(&refused), 1);
}

#[tokio::test]
async fn a_queued_reviewer_of_a_held_account_is_replaced_stopped_and_never_runs_again() {
    let (mut rig, refused, mut state, _) = held_reviewer(
        &[
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        &["inv-2", "inv-4"],
    )
    .await;
    // The quota's pause is over and the task waits in the queue, behind the account's hold.
    let (_, mut member) = state.find_task_mut(&refused).unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;

    let replaced = rig
        .state_where("the queued reviewer replaced by another provider", |state| {
            let names = reviewer_names(state);
            names.iter().any(|name| name == "inv-4") && !names.iter().any(|name| name == "inv-1")
        })
        .await;
    // The hold ends: a task still in the queue would start now.
    rig.advance_history_days(6);
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    let gone = replaced.find_task(&refused).unwrap().member;
    assert_eq!(gone.status(), TaskStatus::Stopped);
    assert_eq!(rig.runs(&refused), 1);
}
