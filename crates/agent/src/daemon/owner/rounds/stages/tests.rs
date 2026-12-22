//! Tests of the stage checks that hold a merge: the log of a hold, once for each stage and tip.

use std::str::FromStr;

use agent_core::config::{AbsolutePath, StageName};
use agent_core::protocol::{Failure, FailureKind};
use agent_core::state::{Acceptance, CommitId};

use super::*;
use crate::daemon::gate::GateQueue;
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::daemon::owner::removal::checkout_of;
use crate::daemon::owner::rounds::stages_question_tests::{
    shared_approved_pr as approved_pr, shared_stage_owner as stage_owner,
};
use crate::daemon::owner::teams::Look;
use crate::fixtures::{repo, task, team_id, team_state};

/// A hold of each stage at one tip is logged once for each stage, under the stage that holds.
#[tokio::test]
async fn a_hold_of_each_stage_at_one_tip_is_logged_once_under_its_own_stage() {
    use crate::daemon::owner::fixture::LogEvents;
    use tracing_subscriber::layer::SubscriberExt;

    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    for stage in [
        StageName::BeforePrMerged,
        StageName::BeforePrMerged,
        StageName::AfterPrPublished,
        StageName::AfterPrPublished,
    ] {
        owner.note_stage_limit_held(&team, &lead, &pr, &tip, stage, &[]);
    }

    let stages: Vec<String> = logs
        .named("checks_decided")
        .into_iter()
        .filter(|row| row.get("outcome").map(String::as_str) == Some("stage_limit_held"))
        .filter_map(|row| row.get("stage").cloned())
        .collect();
    assert_eq!(stages, vec!["before_pr_merged", "after_pr_published"]);
}

/// Rules with one `before_task_closes` check `site` that succeeds, and retries every minute.
const CLOSING_RULES: &str =
    "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"] }]\n";

/// A bare owner of a team waiting to be accepted, with a recorded repository checkout and its origin.
async fn closing_owner(rules: &str) -> (Daemon, Owner, Sinks) {
    let mut state = team_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_acceptance(Acceptance::Pending);
    let daemon = Daemon::new(&state, None);
    daemon.rules(rules);
    let checkout = daemon.home.worktree_dir(&repo(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "main", None, "fixture\n");
    daemon.attach_origin(&checkout);
    let (owner, sinks) = daemon.bare_owner().await;
    (daemon, owner, sinks)
}

/// The acceptance of `owner` for `team`.
fn acceptance_of(owner: &Owner, team: &agent_core::ids::TeamId) -> Option<Acceptance> {
    owner
        .parts
        .state
        .team(team)
        .and_then(|found| found.acceptance())
        .cloned()
}

#[tokio::test]
async fn closing_checks_use_the_repository_checkout_and_pr_stages_keep_the_worktree_source() {
    let (_daemon, owner, _sinks, _tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr_source = owner
        .stage_source(&team, &lead, StageName::AfterPrPublished)
        .await
        .expect("a PR stage source");
    let closing_source = owner
        .stage_source(&team, &lead, StageName::BeforeTaskCloses)
        .await
        .expect("a closing stage source");
    let repository = owner.checkout_of_repo(&lead.repo).await.expect("a repository checkout");
    let worktree_source = checkout_of(&owner.worktree_git(&lead.repo, &lead.task, &lead.agent).unwrap())
        .await
        .unwrap();
    assert_eq!(closing_source, repository);
    assert_eq!(pr_source, worktree_source);
    assert_ne!(
        repository, worktree_source,
        "the fixture must keep the worktree and the repository checkout apart"
    );

    // Once the lead worktree is gone, PR stages fall back to the recorded repository checkout.
    let worktree = owner.parts.store.home().worktree_dir(&lead.repo, &lead.task);
    std::fs::remove_dir_all(&worktree).unwrap();
    let recorded = owner.parts.store.home().root().join("recorded-checkout");
    std::fs::create_dir_all(&recorded).unwrap();
    let snapshot = owner.parts.store.home().snapshot_checkout_file(&lead.repo);
    std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    std::fs::write(&snapshot, recorded.to_str().unwrap()).unwrap();
    let recorded = AbsolutePath::from_str(recorded.to_str().unwrap()).unwrap();
    assert_eq!(
        owner.stage_source(&team, &lead, StageName::AfterPrPublished).await,
        Some(recorded.clone())
    );
    assert_eq!(
        owner.stage_source(&team, &lead, StageName::BeforeTaskCloses).await,
        Some(recorded)
    );
    std::fs::remove_file(&snapshot).unwrap();
    assert_eq!(
        owner.stage_source(&team, &lead, StageName::AfterPrPublished).await,
        None
    );
    assert_eq!(
        owner.stage_source(&team, &lead, StageName::BeforeTaskCloses).await,
        None
    );
}

#[tokio::test]
async fn an_acceptance_with_no_gate_or_no_stage_lane_stays_pending_and_later_queues_one_job() {
    let (_daemon, mut owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let team = team_id(0);

    // No gate service at all.
    let mut look = Look::default();
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert_eq!(acceptance_of(&owner, &team), Some(Acceptance::Pending));
    assert!(!look.changed, "a missing gate does not move the acceptance to checking");
    assert!(owner.watch.stage_runs.is_empty());

    // A gate service without a stage lane rejects the enqueue.
    let (queue, _no_lane) = GateQueue::new();
    let mut owner = owner.with_gate(queue);
    let mut look = Look::default();
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert_eq!(acceptance_of(&owner, &team), Some(Acceptance::Pending));
    assert!(!look.changed);
    assert!(owner.watch.stage_runs.is_empty());

    // A working stage lane queues one job and records checking.
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let mut look = Look::default();
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert!(matches!(
        acceptance_of(&owner, &team),
        Some(Acceptance::Checking { .. })
    ));
    assert!(look.changed);
    let job = lane.try_recv().expect("the acceptance job is queued");
    assert_eq!(job.stage, StageName::BeforeTaskCloses);
    lane.try_recv().expect_err("only one job is queued");
    assert_eq!(owner.watch.stage_runs.len(), 1);
}

#[tokio::test]
async fn an_acceptance_with_a_missing_source_stays_pending() {
    let (daemon, owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let checkout = daemon.home.worktree_dir(&lead.repo, &lead.task);
    let commit: CommitId = head_commit(&checkout);
    std::fs::remove_dir_all(&checkout).unwrap();
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);

    assert!(
        !owner.start_acceptance_stage(&team, &lead, &commit).await.unwrap(),
        "a missing repository checkout queues no acceptance job"
    );
    assert_eq!(acceptance_of(&owner, &team), Some(Acceptance::Pending));
    assert!(owner.watch.stage_runs.is_empty());
    lane.try_recv().expect_err("no acceptance job is queued");
}

/// The commit `HEAD` points at in `checkout`.
fn head_commit(checkout: &std::path::Path) -> CommitId {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().parse().unwrap()
}

#[tokio::test]
async fn an_acceptance_answer_error_returns_to_pending_and_the_next_look_requeues_once() {
    let (_daemon, owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the first job is queued");
    let key = (lead.task.clone(), StageName::BeforeTaskCloses, commit.clone());
    assert!(owner.watch.stage_runs.contains(&key));

    let handle = tokio::spawn(async {});
    let task_id = handle.id();
    drop(handle.await);
    let answer = StageAnswer {
        task: lead.task.clone(),
        team: team.clone(),
        pr: None,
        stage: StageName::BeforeTaskCloses,
        commit: commit.clone(),
        result: Err(Failure {
            kind: FailureKind::Internal,
            message: "the stage service ended without an answer".to_owned(),
        }),
    };
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(!owner.watch.stage_runs.contains(&key), "the dead job is removed");
    assert_eq!(acceptance_of(&owner, &team), Some(Acceptance::Pending));

    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(matches!(
        acceptance_of(&owner, &team),
        Some(Acceptance::Checking { .. })
    ));
    let job = lane.try_recv().expect("the next look queues a recovery job");
    assert_eq!(job.stage, StageName::BeforeTaskCloses);
    assert_eq!(job.commit, commit);
    assert!(
        owner.start_acceptance_stage(&team, &lead, &commit).await.unwrap(),
        "the queued job is still running"
    );
    lane.try_recv()
        .expect_err("a later look does not queue a duplicate job");
    assert_eq!(owner.watch.stage_runs.len(), 1);
}
