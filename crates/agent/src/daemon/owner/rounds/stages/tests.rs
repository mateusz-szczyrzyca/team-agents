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

/// The same rules with the closing check set to `on_fail = "notify"`.
const NOTIFY_CLOSING_RULES: &str = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"notify\" }]\n";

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

/// A failed record of `check` on `commit` for the closing stage, with a path in `owner`'s temporary home.
fn closing_record(
    owner: &Owner,
    commit: &CommitId,
    check: &str,
    result: agent_core::state::StageCheckResult,
) -> StageCheckRecord {
    let log = owner.parts.store.home().root().join("acceptance-fixture.log");
    let log = AbsolutePath::from_str(log.to_str().unwrap()).unwrap();
    StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        check.parse().unwrap(),
        commit.clone(),
        result,
        log,
        crate::fixtures::at(10),
    )
}

/// The task ID and answer an acceptance stage job sends to the owner.
async fn closing_answer(
    owner: &Owner,
    team: &TeamId,
    commit: &CommitId,
    result: Result<Vec<StageCheckRecord>, Failure>,
) -> (tokio::task::Id, StageAnswer) {
    let lead = owner.lead_of(team).unwrap();
    let handle = tokio::spawn(async {});
    let task_id = handle.id();
    drop(handle.await);
    (
        task_id,
        StageAnswer {
            task: lead.task.clone(),
            team: team.clone(),
            pr: None,
            stage: StageName::BeforeTaskCloses,
            commit: commit.clone(),
            result,
        },
    )
}

/// Sends the owner's notifications to a new receiver the test can drain.
fn observe_notices(owner: &mut Owner) -> tokio::sync::mpsc::Receiver<crate::daemon::notifier::Delivery> {
    let (sender, receiver) = tokio::sync::mpsc::channel(64);
    owner.parts.notices = sender;
    receiver
}

/// The bodies of the notifications queued so far.
fn deliver_bodies(notices: &mut tokio::sync::mpsc::Receiver<crate::daemon::notifier::Delivery>) -> Vec<String> {
    let mut bodies = Vec::new();
    while let Ok(delivery) = notices.try_recv() {
        bodies.push(delivery.notification.body().to_owned());
    }
    bodies
}

#[tokio::test]
async fn a_timed_out_acceptance_check_stages_accepting_fails_and_notifies() {
    use agent_core::state::StageCheckResult;

    let (_daemon, owner, _sinks) = closing_owner(NOTIFY_CLOSING_RULES).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the acceptance job is queued");
    let mut notices = observe_notices(&mut owner);
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(
        matches!(
            acceptance_of(&owner, &team),
            Some(Acceptance::Failed { commit: failed, checks, .. })
                if failed == commit && checks == vec!["site".parse::<CheckName>().unwrap()]
        ),
        "a timed-out acceptance check must record failed: {:?}",
        acceptance_of(&owner, &team)
    );
    assert!(
        !owner.closed.contains(&team),
        "a timed-out acceptance check must not close the team"
    );
    let bodies = deliver_bodies(&mut notices);
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(
        bodies[0].contains(&format!("Check site before team {team} is done failed")),
        "{}",
        bodies[0]
    );
    assert!(
        bodies[0].contains("before_task_closes check site timed_out on"),
        "{}",
        bodies[0]
    );
}

#[tokio::test]
async fn a_failed_acceptance_check_stages_accepting_is_notified_once_when_answered_twice() {
    use agent_core::state::StageCheckResult;
    use std::num::NonZeroI32;

    let (_daemon, owner, _sinks) = closing_owner(NOTIFY_CLOSING_RULES).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the acceptance job is queued");
    let mut notices = observe_notices(&mut owner);
    let failed_result = || StageCheckResult::Failed {
        exit_code: NonZeroI32::new(3).unwrap(),
    };
    let record = closing_record(&owner, &commit, "site", failed_result());
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(
        matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })),
        "the first failed answer records failed"
    );

    let failure = Failure {
        kind: FailureKind::Internal,
        message: "the stage service ended without an answer".to_owned(),
    };
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Err(failure)).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert_eq!(
        acceptance_of(&owner, &team),
        Some(Acceptance::Pending),
        "an answer error returns the failed acceptance to pending"
    );
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(
        matches!(
            acceptance_of(&owner, &team),
            Some(Acceptance::Checking { commit: again, .. }) if again == commit
        ),
        "the next look requeues the checks on the unchanged commit"
    );
    lane.try_recv().expect("the requeued acceptance job is queued");
    let record = closing_record(&owner, &commit, "site", failed_result());
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(
        matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })),
        "the second failed answer records failed again"
    );
    let bodies = deliver_bodies(&mut notices);
    assert_eq!(
        bodies.len(),
        1,
        "the same failed check and commit is told once: {bodies:?}"
    );
    assert!(
        bodies[0].contains(&format!("Check site before team {team} is done failed")),
        "{}",
        bodies[0]
    );
}

#[tokio::test]
async fn a_failed_acceptance_base_read_failure_advances_next_look() {
    use std::process::Command;

    let (daemon, owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let mut owner = owner;
    let team = team_id(0);
    let checkout = daemon.home.worktree_dir(&repo(), &task(1));
    let commit: CommitId = head_commit(&checkout);
    let missing = daemon.home.root().join("missing-origin");
    let status = Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["remote", "set-url", "origin", missing.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success(), "the origin can be pointed to a missing path");
    let first_look = crate::fixtures::at(0);
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit,
            checks: Vec::new(),
            since: first_look,
            next_look: first_look,
        });
    let mut look = Look::default();
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert!(look.changed, "advancing next_look marks the look changed");
    assert!(
        matches!(
            acceptance_of(&owner, &team),
            Some(Acceptance::Failed { next_look, .. }) if next_look > first_look
        ),
        "a failed base read moves next_look on: {:?}",
        acceptance_of(&owner, &team)
    );
}

#[tokio::test]
async fn a_pending_acceptance_without_closing_checks_stages_accepting_is_accepted_in_one_look() {
    use agent_core::state::AcceptanceBy;

    let (_daemon, owner, _sinks) = closing_owner("[repo.stages]\nretry_minutes = 1\n").await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, _lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let mut look = Look::default();
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert!(
        matches!(
            acceptance_of(&owner, &team),
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Checks,
                ..
            })
        ),
        "removing every closing check accepts the pending team: {:?}",
        acceptance_of(&owner, &team)
    );
    assert!(look.changed, "accepting marks the look changed");
}

#[tokio::test]
async fn a_pending_acceptance_waits_after_a_failed_base_tip_read() {
    use std::process::Command;

    let (daemon, owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let checkout = daemon.home.worktree_dir(&repo(), &task(1));
    let origin = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(["remote", "get-url", "origin"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let missing = daemon.home.root().join("missing-origin");
    let status = Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["remote", "set-url", "origin", missing.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success(), "the origin can be pointed to a missing path");
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert_eq!(
        acceptance_of(&owner, &team),
        Some(Acceptance::Pending),
        "a failed base read keeps pending"
    );
    let status = Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["remote", "set-url", "origin", origin.trim()])
        .status()
        .unwrap();
    assert!(status.success(), "the origin can be restored");
    let mut look = Look::default();
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert_eq!(
        acceptance_of(&owner, &team),
        Some(Acceptance::Pending),
        "the pending retry waits retry_minutes"
    );
    assert!(!look.changed);
    lane.try_recv().expect_err("no job is queued before the retry");
    daemon.clock.advance(time::Duration::seconds(61));
    owner.look_acceptance(&team, &mut look).await.unwrap();
    assert!(matches!(
        acceptance_of(&owner, &team),
        Some(Acceptance::Checking { .. })
    ));
    lane.try_recv().expect("the retry queues the checks");
}

#[tokio::test]
async fn a_timed_out_acceptance_check_asks_the_lead_and_sends_no_notice() {
    use agent_core::state::StageCheckResult;
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

    let (_daemon, owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the acceptance job is queued");
    let mut notices = observe_notices(&mut owner);
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(
        matches!(
            acceptance_of(&owner, &team),
            Some(Acceptance::Failed { commit: failed, checks, .. })
                if failed == commit && checks == vec!["site".parse::<CheckName>().unwrap()]
        ),
        "a timed-out acceptance check must record failed: {:?}",
        acceptance_of(&owner, &team)
    );
    let bodies = deliver_bodies(&mut notices);
    assert!(
        bodies.is_empty(),
        "a timed-out check with the default ask_human must not send the 3.1 notice: {bodies:?}"
    );
    let lead = owner.lead_of(&team).unwrap();
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&path).expect("the timed-out check asks the lead in a question file");
    assert!(text.contains(&format!("# Questions — {}", lead.task)), "{text}");
    assert!(
        text.contains(&format!(
            "these before_task_closes checks failed on {commit} of the base branch"
        )),
        "{text}"
    );
    assert!(text.contains("site") && text.contains("timed_out"), "{text}");
    assert!(text.contains("a) Run the failed checks again."), "{text}");
    assert!(text.contains("b) Accept the team as done."), "{text}");
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
}

#[tokio::test]
async fn a_deferred_acceptance_question_is_asked_when_the_lead_returns_to_rest() {
    use agent_core::state::StageCheckResult;
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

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
    lane.try_recv().expect("the acceptance job is queued");
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(
        matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })),
        "the failed acceptance is recorded while the lead runs"
    );
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    assert!(!path.exists(), "the question waits while the lead runs");
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(!path.exists(), "the question still waits while the lead runs");
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Waiting)
        .unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(path.exists(), "the question is asked once the lead is at rest");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("these before_task_closes checks failed on"), "{text}");
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.questions().len(), 1);
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.questions().len(), 1, "the question is asked once");
}

/// Answers the first acceptance question of `lead` with `a`, as `agent answer` does, and applies it.
async fn answer_first_acceptance_question_a(owner: &mut Owner, team: &TeamId, lead: &Lead) {
    use agent_core::questions::{QuestionsFile, Verdict};
    use agent_core::state::{AnsweredVia, Timestamp};
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

    let first_path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&first_path).expect("the first failure asks question 1");
    let mut file = QuestionsFile::parse(&text).unwrap();
    file.set_verdict(NonZeroU32::MIN, Some(Verdict::from_text("a").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .answer_question(NonZeroU32::MIN, now, AnsweredVia::Command, None)
        .unwrap();
    let mut events = Vec::new();
    owner
        .move_to(&lead.task, team, TaskStatus::Queued, &mut events)
        .unwrap();
    owner
        .move_to(&lead.task, team, TaskStatus::Running, &mut events)
        .unwrap();
    owner
        .move_to(&lead.task, team, TaskStatus::Waiting, &mut events)
        .unwrap();
    owner
        .settle_acceptance_answer(&lead.task, NonZeroU32::MIN, &file)
        .await
        .unwrap();
}

/// Saves and reloads `owner`, recovering its acceptance questions, as a daemon restart does.
async fn restart_acceptance_owner(daemon: &Daemon, owner: Owner) -> Owner {
    owner.save().await.unwrap();
    drop(owner);
    let (mut owner, _sinks) = Box::pin(daemon.bare_owner()).await;
    owner.recover_acceptance_questions().await.unwrap();
    owner
}

/// Records a second failure of `record` and delivers it while `lead` runs.
async fn fail_acceptance_again_while_lead_runs(
    owner: &mut Owner,
    team: &TeamId,
    lead: &Lead,
    commit: &CommitId,
    record: StageCheckRecord,
) {
    use agent_core::status::TaskStatus;

    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Queued)
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let (task_id, answer) = closing_answer(owner, team, commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
}

#[tokio::test]
async fn a_second_failed_acceptance_after_answer_a_asks_its_question_when_the_lead_rests() {
    use agent_core::state::{AcceptanceQuestionState, StageCheckResult};
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

    let (daemon, owner, _sinks) = closing_owner(CLOSING_RULES).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();

    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the first acceptance job is queued");
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record.clone()])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();

    answer_first_acceptance_question_a(&mut owner, &team, &lead).await;
    assert!(
        matches!(acceptance_of(&owner, &team), Some(Acceptance::Checking { commit: again, .. }) if again == commit),
        "answer a starts the failed check again: {:?}",
        acceptance_of(&owner, &team)
    );
    lane.try_recv().expect("answer a queues the failed check again");
    assert!(
        owner
            .watch
            .acceptance_questions
            .get(&lead.task)
            .is_some_and(|question| { question.state == AcceptanceQuestionState::RunAgain && question.applied }),
        "the answered sidecar stays applied"
    );

    fail_acceptance_again_while_lead_runs(&mut owner, &team, &lead, &commit, record).await;
    let second_path = owner
        .parts
        .store
        .home()
        .questions_file(&lead.task, NonZeroU32::new(2).unwrap());
    assert!(!second_path.exists(), "question 2 waits while the lead runs");
    assert!(
        owner.watch.acceptance_question_deferred.contains(&team),
        "question 2 is deferred while the lead runs"
    );
    assert!(
        matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })),
        "the second failure keeps the team failed"
    );

    let mut owner = Box::pin(restart_acceptance_owner(&daemon, owner)).await;
    assert!(
        !second_path.exists(),
        "recovery keeps question 2 deferred while the lead runs"
    );
    assert!(
        owner.watch.acceptance_question_deferred.contains(&team),
        "the deferral survives recovery"
    );
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Waiting)
        .unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(
        second_path.exists(),
        "question 2 is asked when the lead returns to rest"
    );
    let second = std::fs::read_to_string(&second_path).unwrap();
    assert!(second.contains("these before_task_closes checks failed on"), "{second}");
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.questions().len(), 2);
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(2)
    );
    assert!(
        owner
            .watch
            .acceptance_questions
            .get(&lead.task)
            .is_some_and(|question| {
                question.number == NonZeroU32::new(2).unwrap() && question.state == AcceptanceQuestionState::Waiting
            }),
        "question 2 replaces the applied sidecar of question 1"
    );
}

#[tokio::test]
async fn a_refused_follow_up_while_the_lead_runs_keeps_its_question_across_a_restart_until_rest() {
    use agent_core::state::StageCheckResult;
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (daemon, owner, _sinks) = closing_owner(rules).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the acceptance job is queued");
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    assert!(!path.exists(), "the refused question waits while the lead runs");
    assert!(matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })));
    assert!(owner.watch.acceptance_question_deferred.contains(&team));

    let mut owner = Box::pin(restart_acceptance_owner(&daemon, owner)).await;
    assert!(!path.exists(), "the refusal survives a restart while the lead runs");
    assert!(
        owner.watch.acceptance_question_deferred.contains(&team),
        "the deferral survives recovery"
    );
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(
        lane.try_recv().is_err(),
        "no second follow-up or check is attempted while the refused question waits"
    );
    assert!(matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })));

    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Waiting)
        .unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert!(
        path.exists(),
        "the refused follow-up asks the human when the lead rests"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("these before_task_closes checks failed on"), "{text}");
    assert!(text.contains("was not started"), "{text}");
    assert!(text.contains("fix-site.md"), "the refusal text is kept: {text}");
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.questions().len(), 1);
    assert!(
        owner.parts.state.teams().iter().all(|t| t.follow_up_of().is_none()),
        "no follow-up team is started for a refused start"
    );
}

#[tokio::test]
async fn a_deferred_refused_follow_up_keeps_a_deferred_sidecar_without_a_waiting_question() {
    use std::num::NonZeroU32;

    use agent_core::state::StageCheckResult;
    use agent_core::status::TaskStatus;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, owner, _sinks) = closing_owner(rules).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the acceptance job is queued");
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert!(matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })));
    let sidecar = owner
        .parts
        .store
        .load_acceptance_question(&lead.task)
        .await
        .unwrap()
        .expect("the deferred refusal is kept in the sidecar");
    assert_eq!(
        format!("{:?}", sidecar.state),
        "Deferred",
        "a deferred refusal is not Waiting"
    );
    assert_eq!(sidecar.number, NonZeroU32::MIN);
    assert!(
        sidecar
            .refusal
            .as_deref()
            .is_some_and(|text| text.contains("fix-site.md")),
        "the refusal keeps the file name: {:?}",
        sidecar.refusal
    );
    assert!(
        !owner.acceptance_question_waits(&lead.task, NonZeroU32::MIN),
        "a deferred refusal never looks like a waiting question"
    );
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    assert!(!path.exists(), "no question file is written while deferred");
}

#[tokio::test]
async fn a_refused_follow_up_leaves_the_leads_own_question_and_asks_its_second_after_rest() {
    use std::num::NonZeroU32;

    use agent_core::state::{Question, StageCheckResult};
    use agent_core::status::TaskStatus;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, owner, _sinks) = closing_owner(rules).await;
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let Some(Acceptance::Checking { commit, .. }) = acceptance_of(&owner, &team) else {
        panic!("the acceptance starts checking");
    };
    lane.try_recv().expect("the acceptance job is queued");
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    let own_path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let own_text = "# Questions\n\n## 1. Own?\n**Verdict:**\n";
    std::fs::write(&own_path, own_text).unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .ask_question(Question::new(
            NonZeroU32::MIN,
            AbsolutePath::from_str(own_path.to_str().unwrap()).unwrap(),
            crate::fixtures::at(0),
        ))
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    owner
        .member_mut(&lead.task)
        .unwrap()
        .1
        .transition(TaskStatus::Questions)
        .unwrap();
    let (task_id, answer) = closing_answer(&owner, &team, &commit, Ok(vec![record])).await;
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&own_path).unwrap(),
        own_text,
        "the lead's own question file is left unchanged"
    );
    let second_path = owner
        .parts
        .store
        .home()
        .questions_file(&lead.task, NonZeroU32::new(2).unwrap());
    assert!(
        !second_path.exists(),
        "no acceptance question file is written while the lead's own question is open"
    );
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.questions().len(), 1, "no question number is taken");
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
    let sidecar = owner
        .parts
        .store
        .load_acceptance_question(&lead.task)
        .await
        .unwrap()
        .expect("the deferred refusal is kept in the sidecar");
    assert_eq!(format!("{:?}", sidecar.state), "Deferred");
    assert_eq!(sidecar.number, NonZeroU32::MIN);
    assert!(
        sidecar
            .refusal
            .as_deref()
            .is_some_and(|text| text.contains("fix-site.md"))
    );

    answer_first_acceptance_question_a(&mut owner, &team, &lead).await;
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    let text = std::fs::read_to_string(&second_path).expect("the refusal is asked as question 2 once the lead rests");
    assert!(text.contains("was not started"), "{text}");
    assert!(text.contains("fix-site.md"), "{text}");
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.questions().len(), 2);
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(2)
    );
    assert!(owner.acceptance_question_waits(&lead.task, NonZeroU32::new(2).unwrap()));
}

#[tokio::test]
async fn a_lost_follow_up_start_after_a_restart_asks_the_human_instead() {
    use std::num::NonZeroU32;

    use agent_core::state::StageCheckResult;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, mut owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let checkout = owner.parts.store.home().worktree_dir(&repo(), &task(1));
    let commit = head_commit(&checkout);
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit: commit.clone(),
            checks: vec!["site".parse().unwrap()],
            since: crate::fixtures::at(10),
            next_look: crate::fixtures::at(70),
        });
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    owner.recover_follow_ups().await.unwrap();
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&path).expect("the lost follow-up start asks the human");
    assert!(text.contains("was not started"), "{text}");
    assert!(text.contains("fix-site.md"), "{text}");
    assert!(
        matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })),
        "the failed acceptance waits for the human"
    );
}

#[tokio::test]
async fn a_recovered_follow_up_without_stage_records_keeps_the_failed_checks_in_its_question() {
    use std::num::NonZeroU32;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, mut owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let checkout = owner.parts.store.home().worktree_dir(&repo(), &task(1));
    let commit = head_commit(&checkout);
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit,
            checks: vec!["site".parse().unwrap()],
            since: crate::fixtures::at(10),
            next_look: crate::fixtures::at(70),
        });
    owner.recover_follow_ups().await.unwrap();
    let sidecar = owner
        .parts
        .store
        .load_acceptance_question(&lead.task)
        .await
        .unwrap()
        .expect("the fallback question is kept in the sidecar");
    assert_eq!(sidecar.checks, vec!["site".parse().unwrap()]);
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&path).expect("the fallback question is asked");
    assert!(
        text.contains("- site"),
        "the fallback question lists the failed check: {text}"
    );
}

#[tokio::test]
async fn a_recovered_follow_up_with_unreadable_stage_records_keeps_the_failed_checks_in_its_question() {
    use std::num::NonZeroU32;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, mut owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let checkout = owner.parts.store.home().worktree_dir(&repo(), &task(1));
    let commit = head_commit(&checkout);
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit,
            checks: vec!["site".parse().unwrap()],
            since: crate::fixtures::at(10),
            next_look: crate::fixtures::at(70),
        });
    let stages = owner.parts.store.home().stages_file(&lead.task);
    std::fs::create_dir_all(stages.parent().unwrap()).unwrap();
    std::fs::write(&stages, "{not json").unwrap();
    owner.recover_follow_ups().await.unwrap();
    let sidecar = owner
        .parts
        .store
        .load_acceptance_question(&lead.task)
        .await
        .unwrap()
        .expect("the fallback question is kept in the sidecar");
    assert_eq!(sidecar.checks, vec!["site".parse().unwrap()]);
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&path).expect("the fallback question is asked");
    assert!(
        text.contains("the failed check records cannot be read"),
        "the question names the unreadable records: {text}"
    );
    assert!(
        text.contains("- site"),
        "the fallback question lists the failed check: {text}"
    );
}

#[tokio::test]
async fn a_restart_retries_a_follow_up_start_that_was_interrupted() {
    use agent_core::state::StageCheckResult;

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, mut owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let checkout = owner.parts.store.home().worktree_dir(&repo(), &task(1));
    let commit = head_commit(&checkout);
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit: commit.clone(),
            checks: vec!["site".parse().unwrap()],
            since: crate::fixtures::at(10),
            next_look: crate::fixtures::at(70),
        });
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    std::fs::write(record.log.as_path(), "site is down\n").unwrap();
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    let rules_dir = owner.parts.store.home().rules_dir().join(repo().as_str());
    std::fs::create_dir_all(&rules_dir).unwrap();
    std::fs::write(
        rules_dir.join("fix-site.md"),
        "Repair the site.\n1. Fix the site\n[ ] 1.1 Find the broken link\n",
    )
    .unwrap();
    owner.recover_follow_ups().await.unwrap();
    assert!(
        owner.watch.follow_up_pending.contains(&team) || !owner.watch.follow_up_answers.is_empty(),
        "the interrupted follow-up start is attempted again"
    );
}

#[tokio::test]
async fn a_recovered_follow_up_sends_the_started_notice_before_the_done_notice() {
    use agent_core::state::{AcceptanceBy, Crew, MergeMode, StageCheckResult, State, TaskListText, Team};

    use crate::fixtures::{at, member, normal};

    let source = team_id(0);
    let commit: CommitId = "a".repeat(40).parse().unwrap();
    let check: CheckName = "site".parse().unwrap();
    let list = "Build the thing.\n1. First\n[x] 1.1 Done item\n";
    let mut lead_member = member(1, normal("claude-1"));
    lead_member.transition(agent_core::status::TaskStatus::Running).unwrap();
    lead_member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
    let crew = Crew::solo(lead_member).unwrap();
    let mut team = Team::new(
        source.clone(),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list.to_owned()).unwrap(),
        crew,
    );
    team.record_acceptance(Acceptance::Failed {
        commit: commit.clone(),
        checks: vec![check.clone()],
        since: at(10),
        next_look: at(70),
    });
    let mut follow = Team::new(
        team_id(1),
        repo(),
        at(20),
        MergeMode::Autopilot,
        TaskListText::new("Follow the site.\n1. Fix\n[ ] 1.1 Fix it\n".to_owned()).unwrap(),
        Crew::solo(member(2, normal("claude-1"))).unwrap(),
    );
    follow.record_follow_up_of(source.clone());
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state.insert_team(follow).unwrap();
    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let daemon = Daemon::new(&state, None);
    daemon.rules(rules);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&source).unwrap();
    let record = closing_record(
        &owner,
        &commit,
        "site",
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap(),
        },
    );
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    let mut notices = observe_notices(&mut owner);
    owner.recover_follow_ups().await.unwrap();
    let bodies = deliver_bodies(&mut notices);
    let started = bodies
        .iter()
        .position(|body| {
            body.contains(&format!(
                "Team {} started to follow up check site of team {source}",
                team_id(1)
            ))
        })
        .unwrap_or_else(|| panic!("the recovered follow-up tells its start: {bodies:?}"));
    let done = bodies
        .iter()
        .position(|body| body.contains(&format!("Team {source} is finished")))
        .unwrap_or_else(|| panic!("the accepted source team is done: {bodies:?}"));
    assert!(
        started < done,
        "the started notice precedes the done notice: {bodies:?}"
    );
    assert!(
        matches!(
            acceptance_of(&owner, &source),
            Some(Acceptance::Accepted {
                by: AcceptanceBy::FollowUp(id),
                ..
            }) if id == team_id(1)
        ),
        "the source is accepted by its follow-up"
    );
}

#[tokio::test]
async fn a_restart_after_an_applied_follow_up_question_recovers_the_new_failure() {
    use std::num::NonZeroU32;

    use agent_core::state::{AcceptanceQuestion, AcceptanceQuestionState, StageCheckResult};

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    let (_daemon, mut owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let checkout = owner.parts.store.home().worktree_dir(&repo(), &task(1));
    let commit = head_commit(&checkout);
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit: commit.clone(),
            checks: vec!["site".parse().unwrap()],
            since: crate::fixtures::at(10),
            next_look: crate::fixtures::at(70),
        });
    let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
    std::fs::write(record.log.as_path(), "site is down\n").unwrap();
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    owner
        .parts
        .store
        .save_acceptance_question(
            &lead.task,
            &AcceptanceQuestion {
                number: NonZeroU32::MIN,
                team: team.clone(),
                commit: commit.clone(),
                checks: vec!["site".parse().unwrap()],
                state: AcceptanceQuestionState::RunAgain,
                applied: true,
                refusal: None,
                follow_up_text: None,
            },
        )
        .await
        .unwrap();
    owner.recover_follow_ups().await.unwrap();
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&path).expect("restart recovers the follow-up or reports its refusal");
    assert!(text.contains("was not started"), "{text}");
    assert!(text.contains("fix-site.md"), "{text}");
    assert!(matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })));
}

#[tokio::test]
async fn a_restart_skips_follow_up_recovery_while_a_sidecar_still_handles_the_failure() {
    use std::num::NonZeroU32;

    use agent_core::state::{AcceptanceQuestion, AcceptanceQuestionState, StageCheckResult};

    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";
    for (state, refusal) in [
        (AcceptanceQuestionState::Waiting, None),
        (AcceptanceQuestionState::Deferred, Some("refused")),
        (AcceptanceQuestionState::RunAgain, None),
        (AcceptanceQuestionState::Accept, None),
    ] {
        let (_daemon, mut owner, _sinks) = closing_owner(rules).await;
        let team = team_id(0);
        let lead = owner.lead_of(&team).unwrap();
        let checkout = owner.parts.store.home().worktree_dir(&repo(), &task(1));
        let commit = head_commit(&checkout);
        owner
            .parts
            .state
            .team_mut(&team)
            .unwrap()
            .record_acceptance(Acceptance::Failed {
                commit: commit.clone(),
                checks: vec!["site".parse().unwrap()],
                since: crate::fixtures::at(10),
                next_look: crate::fixtures::at(70),
            });
        let record = closing_record(&owner, &commit, "site", StageCheckResult::TimedOut);
        owner
            .parts
            .store
            .save_stage_records(&lead.task, std::slice::from_ref(&record))
            .await
            .unwrap();
        owner
            .parts
            .store
            .save_acceptance_question(
                &lead.task,
                &AcceptanceQuestion {
                    number: NonZeroU32::MIN,
                    team: team.clone(),
                    commit: commit.clone(),
                    checks: vec!["site".parse().unwrap()],
                    state,
                    applied: false,
                    refusal: refusal.map(str::to_owned),
                    follow_up_text: None,
                },
            )
            .await
            .unwrap();
        owner.recover_follow_ups().await.unwrap();
        let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
        assert!(
            !path.exists(),
            "an unapplied sidecar still handles this failure: {state:?}"
        );
        assert!(
            matches!(acceptance_of(&owner, &team), Some(Acceptance::Failed { .. })),
            "the acceptance stays failed: {state:?}"
        );
    }
}

/// [`closing_owner`] whose lead ran in an open round, which the state records; returns the round too.
async fn closing_owner_in_round(rules: &str) -> (Daemon, Owner, Sinks, agent_core::ids::RoundId) {
    let round: agent_core::ids::RoundId = "round-20261111-153001-c1os".parse().unwrap();
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.record_acceptance(Acceptance::Pending);
        team.open_round(round.clone(), Some("1.1".parse().unwrap()), crate::fixtures::at(10))
            .unwrap();
        team.begin_run(
            &task(1),
            agent_core::state::NewRun {
                id: crate::fixtures::run(1),
                at: crate::fixtures::at(20),
                session: None,
                rounds: vec![round.clone()],
            },
        )
        .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.rules(rules);
    let checkout = daemon.home.worktree_dir(&repo(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "main", None, "fixture\n");
    daemon.attach_origin(&checkout);
    let (owner, sinks) = daemon.bare_owner().await;
    (daemon, owner, sinks, round)
}

#[tokio::test]
async fn a_stage_job_of_a_lead_in_a_round_is_a_stage_blocker_of_that_round() {
    let (daemon, owner, _sinks, round) = closing_owner_in_round(CLOSING_RULES).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);

    assert!(owner.start_acceptance_stage(&team, &lead, &commit).await.unwrap());

    // The job waits in the lane, still counted: the owner reads it as a stage blocker of its round. The round also waits
    // for its queued task, which the harness owes too.
    let job = lane.try_recv().expect("the acceptance job is queued");
    assert_eq!(job.round, Some(round.clone()));
    assert_eq!(
        owner.restart_check(),
        agent_core::protocol::Reply::RestartCheck {
            blockers: vec![
                agent_core::decide::restart::RestartBlocker::Harness {
                    round: round.clone(),
                    obligation: agent_core::decide::wait::Obligation::QueuedRun,
                },
                agent_core::decide::restart::RestartBlocker::StageJob { round },
            ],
        }
    );
}

/// Rules with the two observed `after_pr_merged` checks `first` and `second`, retried every 5 and 7 minutes.
const TWO_OBSERVED_RULES: &str = "[repo.stages]\nafter_pr_merged = [\n  { name = \"first\", run = [\"true\"], observe_minutes = 60, every_minutes = 5 },\n  { name = \"second\", run = [\"true\"], observe_minutes = 60, every_minutes = 7 },\n]\n";

#[tokio::test]
async fn a_stage_answer_updates_only_the_checks_that_ran() {
    let (daemon, owner, _sinks) = closing_owner(TWO_OBSERVED_RULES).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let observations: Vec<StageObservation> = ["first", "second"]
        .iter()
        .map(|name| StageObservation {
            stage: StageName::AfterPrMerged,
            check: name.parse().unwrap(),
            commit: commit.clone(),
            started_at: now,
        })
        .collect();
    let mut owner = owner;
    owner
        .parts
        .store
        .save_observations(&lead.task, &observations)
        .await
        .unwrap();
    let later = Timestamp::from_utc(now.as_utc() + time::Duration::minutes(50)).unwrap();
    let second = (
        lead.task.clone(),
        StageName::AfterPrMerged,
        commit.clone(),
        "second".parse::<CheckName>().unwrap(),
    );
    owner.watch.stage_observations.insert(
        second.clone(),
        PendingStageObservation {
            team: team.clone(),
            pr: None,
            next_try: later,
        },
    );
    let handle = tokio::spawn(async {});
    let task_id = handle.id();
    drop(handle.await);
    let answer = StageAnswer {
        task: lead.task.clone(),
        team: team.clone(),
        pr: None,
        stage: StageName::AfterPrMerged,
        commit: commit.clone(),
        result: Ok(Vec::new()),
    };
    owner.stage_answer_done(Ok((task_id, answer))).await.unwrap();

    let first = (
        lead.task.clone(),
        StageName::AfterPrMerged,
        commit,
        "first".parse::<CheckName>().unwrap(),
    );
    assert_eq!(
        owner
            .watch
            .stage_observations
            .get(&second)
            .map(|pending| pending.next_try),
        Some(later),
        "a check that did not run in the job keeps its next try"
    );
    assert!(
        !owner.watch.stage_observations.contains_key(&first),
        "a check that did not run in the job is not queued again"
    );
}

#[tokio::test]
async fn observed_check_preparation_skips_checks_already_recorded() {
    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n  { name = \"first\", run = [\"true\"], observe_minutes = 60, every_minutes = 5 },\n  { name = \"second\", run = [\"true\"], observe_minutes = 60, every_minutes = 5 },\n]\n";
    let (daemon, owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let record = closing_record(&owner, &commit, "first", agent_core::state::StageCheckResult::Passed);
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    lane.try_recv().expect("the closing job is queued");
    let observations: Vec<StageObservation> =
        serde_json::from_slice(&std::fs::read(owner.parts.store.home().observations_file(&lead.task)).unwrap())
            .unwrap();
    let names: Vec<&str> = observations.iter().map(|entry| entry.check.as_str()).collect();
    assert_eq!(names, ["second"], "a check already passed is not observed again");
}

#[tokio::test]
async fn an_observed_check_started_with_no_stage_lane_leaves_no_observation() {
    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], observe_minutes = 60, every_minutes = 5 }]\n";
    let (_daemon, owner, _sinks) = closing_owner(rules).await;
    let (queue, _no_lane) = GateQueue::new();
    let mut owner = owner.with_gate(queue);
    let team = team_id(0);
    owner.look_acceptance(&team, &mut Look::default()).await.unwrap();
    assert_eq!(acceptance_of(&owner, &team), Some(Acceptance::Pending));
    let lead = owner.lead_of(&team).unwrap();
    assert!(
        !owner.parts.store.home().observations_file(&lead.task).exists(),
        "a refused enqueue leaves no observation start time"
    );
}

#[tokio::test]
async fn an_observed_check_beside_a_pending_agent_check_waits() {
    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n  { name = \"site\", run = [\"true\"], observe_minutes = 60, every_minutes = 5 },\n  { name = \"judge\", kind = \"agent\", checklist = \"cl.md\" },\n]\n";
    let (daemon, owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let observation = StageObservation {
        stage: StageName::BeforeTaskCloses,
        check: "site".parse().unwrap(),
        commit: commit.clone(),
        started_at: now,
    };
    let mut owner = owner;
    owner
        .parts
        .store
        .save_observations(&lead.task, std::slice::from_ref(&observation))
        .await
        .unwrap();
    owner.watch.stage_observations.insert(
        (
            lead.task.clone(),
            StageName::BeforeTaskCloses,
            commit.clone(),
            "site".parse().unwrap(),
        ),
        PendingStageObservation {
            team: team.clone(),
            pr: None,
            next_try: Timestamp::from_utc(now.as_utc() + time::Duration::minutes(5)).unwrap(),
        },
    );
    let mut found = owner.parts.state.team_mut(&team).unwrap();
    found.record_acceptance(Acceptance::Checking {
        commit: commit.clone(),
        since: now,
    });
    let request = agent_runtime::agentbus::RequestId::new(std::num::NonZeroU64::new(1).unwrap());
    owner.stage_agents.by_request.insert(
        request,
        crate::daemon::owner::rounds::stages_agent::StageAgentRequest {
            team: team.clone(),
            task: lead.task.clone(),
            pr: None,
            stage: StageName::BeforeTaskCloses,
            commit: commit.clone(),
            check: "judge".parse().unwrap(),
            source: AbsolutePath::from_str(daemon.home.root().to_str().unwrap()).unwrap(),
            last_ending: None,
            earlier: Vec::new(),
        },
    );
    let (queue, _gate_jobs) = GateQueue::new();
    let (queue, mut lane) = queue.with_stage_lane();
    let mut owner = owner.with_gate(queue);
    owner.acceptance_done(&team, &commit, &[]).await.unwrap();
    lane.try_recv()
        .expect_err("no job is queued while the agent check is pending");
}

#[tokio::test]
async fn recovery_keeps_a_passed_record_over_an_expired_observation() {
    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], observe_minutes = 1, every_minutes = 1 }]\n";
    let (daemon, owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let passed = closing_record(&owner, &commit, "site", agent_core::state::StageCheckResult::Passed);
    let mut owner = owner;
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&passed))
        .await
        .unwrap();
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let observation = StageObservation {
        stage: StageName::BeforeTaskCloses,
        check: "site".parse().unwrap(),
        commit: commit.clone(),
        started_at: now,
    };
    owner
        .parts
        .store
        .save_observations(&lead.task, std::slice::from_ref(&observation))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::minutes(5));
    owner.recover_stage_observations().await.unwrap();

    let records = owner.parts.store.load_stage_records(&lead.task).await.unwrap();
    assert_eq!(
        records,
        vec![passed],
        "recovery keeps a passed record over an expired observation"
    );
    let observations = owner.parts.store.load_observations(&lead.task).await.unwrap();
    assert!(observations.is_empty(), "the stale observation entry is removed");
}

#[tokio::test]
async fn an_observed_after_merge_check_keeps_its_team_open_while_running() {
    let rules = "[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 60, every_minutes = 5 }]\n";
    let (daemon, owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let mut owner = owner;
    owner
        .watch
        .stage_runs
        .insert((lead.task.clone(), StageName::AfterPrMerged, commit));
    assert!(
        owner.after_merge_question_open(&team),
        "a running observed after-merge check keeps the team open"
    );
}

#[tokio::test]
async fn an_observation_timeout_refuses_a_symlinked_log_and_leaves_the_target_unchanged() {
    let rules = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], observe_minutes = 1, every_minutes = 1 }]\n";
    let (daemon, owner, _sinks) = closing_owner(rules).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let commit = head_commit(&daemon.home.worktree_dir(&lead.repo, &lead.task));
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let observation = StageObservation {
        stage: StageName::BeforeTaskCloses,
        check: "site".parse().unwrap(),
        commit: commit.clone(),
        started_at: now,
    };
    let mut owner = owner;
    owner
        .parts
        .store
        .save_observations(&lead.task, std::slice::from_ref(&observation))
        .await
        .unwrap();
    let log = daemon
        .home
        .records_dir(&lead.task)
        .join(format!("stage-before_task_closes-site-{}.log", commit.as_str()));
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let target = daemon.home.root().join("observation-timeout-target");
    std::fs::write(&target, "untouched\n").unwrap();
    std::os::unix::fs::symlink(&target, &log).unwrap();
    daemon.clock.advance(time::Duration::minutes(5));

    let error = owner
        .recover_stage_observations()
        .await
        .expect_err("a symlinked observation log is refused");
    assert!(matches!(error, OwnerError::WriteRecord { .. }), "{error:?}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched\n");
    let records = owner.parts.store.load_stage_records(&lead.task).await.unwrap();
    assert!(
        records.is_empty(),
        "no timed_out record is written when the log cannot be opened: {records:?}"
    );
}
