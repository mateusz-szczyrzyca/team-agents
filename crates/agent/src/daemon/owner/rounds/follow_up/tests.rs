//! The follow-up start request and its answer: typed refusals, the worker roster, the quoted task list, a stale
//! source, and a lost start channel.

use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, CheckName, RulesFileName, StageName};
use agent_core::ids::TeamId;
use agent_core::protocol::{Failure, Reply};
use agent_core::state::{Acceptance, AcceptanceBy, CommitId, StageCheckRecord, StageCheckResult};
use agent_core::status::TaskStatus;
use tokio::sync::oneshot;

use super::{FollowUpCompletion, FollowUpList, Owner};
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::fixtures::{at, repo, team_id, team_state};

/// Rules whose `before_task_closes` check `site` starts a follow-up from `fix-site.md` on failure.
const RULES: &str = "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n";

/// A failed receipt of a follow-up start answer, made by dropping the sender.
async fn lost_answer() -> oneshot::error::RecvError {
    let (sender, receiver) = oneshot::channel::<Result<Reply, Failure>>();
    drop(sender);
    receiver.await.expect_err("a dropped sender loses the answer")
}

/// A finished task ID for the answer of a spawned start.
async fn finished_task_id() -> tokio::task::Id {
    let handle = tokio::spawn(async {});
    let id = handle.id();
    handle.await.unwrap();
    id
}

/// Sends the owner's notifications to a receiver the test can drain.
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

/// An owner of team 0 with a failed acceptance on `commit`, a recorded checkout and `fix-site.md` when given.
async fn request_owner(
    follow_up_file: Option<&str>,
) -> (Daemon, Owner, Sinks, TeamId, StageCheckRecord, RulesFileName, CommitId) {
    let source = team_id(0);
    let commit: CommitId = "a".repeat(40).parse().unwrap();
    let check: CheckName = "site".parse().unwrap();
    let mut state = team_state();
    state.team_mut(&source).unwrap().record_acceptance(Acceptance::Failed {
        commit: commit.clone(),
        checks: vec![check.clone()],
        since: at(10),
        next_look: at(70),
    });
    let daemon = Daemon::new(&state, None);
    daemon.rules(RULES);
    let checkout = daemon.home.root().join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    let snapshot = daemon.home.snapshot_checkout_file(&repo());
    std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    std::fs::write(&snapshot, checkout.to_str().unwrap()).unwrap();
    let log = daemon.home.root().join("site.log");
    std::fs::write(&log, "site is down\n").unwrap();
    if let Some(text) = follow_up_file {
        let rules = daemon.home.rules_dir().join(repo().as_str());
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::write(rules.join("fix-site.md"), text).unwrap();
    }
    let record = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        check,
        commit.clone(),
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(10),
    );
    let file: RulesFileName = "fix-site.md".parse().unwrap();
    let (owner, sinks) = daemon.bare_owner().await;
    (daemon, owner, sinks, source, record, file, commit)
}

/// The valid follow-up task list the request tests start from.
const LIST: &str = "Repair the site.\n1. Fix the site\n[ ] 1.1 Find the broken link\n";

#[tokio::test]
async fn a_follow_up_refusal_is_a_typed_error_with_the_cause() {
    let (_daemon, owner, _sinks, source, record, file, _commit) = request_owner(None).await;
    let refusal = owner
        .follow_up_request(&source, &record, FollowUpList::File(file))
        .await
        .unwrap_err();
    let name = std::any::type_name_of_val(&refusal);
    assert!(
        name.contains("FollowUpRefusal"),
        "a refused follow-up is a typed refusal, not {name}"
    );
    assert!(
        refusal.to_string().contains("fix-site.md"),
        "the refusal names the file: {refusal}"
    );
}

#[tokio::test]
async fn the_follow_up_request_keeps_the_workers_of_the_crew() {
    let (_daemon, owner, _sinks, source, record, file, _commit) = request_owner(Some(LIST)).await;
    let request = owner
        .follow_up_request(&source, &record, FollowUpList::File(file))
        .await
        .unwrap();
    let names: Vec<String> = request.agents.as_slice().iter().map(ToString::to_string).collect();
    assert!(
        names.iter().any(|name| name == "glm-1"),
        "the worker is in the follow-up roster: {names:?}"
    );
    assert_eq!(names.len(), 3, "coordinator, member and worker: {names:?}");
}

#[tokio::test]
async fn a_follow_up_file_with_suspect_items_is_refused() {
    let file_text = "Repair the site.\n- [ ] 1.1 Hidden item\n1. Fix the site\n[ ] 1.1 Find the broken link\n";
    let (_daemon, owner, _sinks, source, record, file, _commit) = request_owner(Some(file_text)).await;
    let refusal = owner
        .follow_up_request(&source, &record, FollowUpList::File(file))
        .await
        .unwrap_err();
    let text = refusal.to_string();
    assert!(text.contains("look like items"), "{text}");
    assert!(text.contains("line 2"), "{text}");
    assert!(text.contains("fix-site.md"), "{text}");
}

#[tokio::test]
async fn a_follow_up_file_with_invalid_worker_steps_is_refused() {
    let file_text = "Repair the site.\n\n1. Fix the site\n[ ] 1.1 Find the broken link\n    Worker steps:\n    - W1\n";
    let (_daemon, owner, _sinks, source, record, file, _commit) = request_owner(Some(file_text)).await;
    let refusal = owner
        .follow_up_request(&source, &record, FollowUpList::File(file))
        .await
        .unwrap_err();
    let text = refusal.to_string();
    assert!(text.contains("fix-site.md"), "{text}");
    assert!(text.contains("worker step has no title"), "{text}");
}

#[tokio::test]
async fn a_follow_up_file_with_invalid_produces_is_refused() {
    let file_text =
        "Repair the site.\n\n1. Fix the site\n[ ] 1.1 Find the broken link\n    Produces: task-list ../escape.md\n";
    let (_daemon, owner, _sinks, source, record, file, _commit) = request_owner(Some(file_text)).await;
    let refusal = owner
        .follow_up_request(&source, &record, FollowUpList::File(file))
        .await
        .unwrap_err();
    let super::FollowUpRefusal::InvalidProduced(name, cause) = &refusal else {
        panic!("expected FollowUpRefusal::InvalidProduced, got {refusal:?}");
    };
    assert!(name.ends_with("fix-site.md"), "{name}");
    assert!(
        matches!(cause, agent_core::task_list::ProducedError::InvalidPath { .. }),
        "expected InvalidPath, got {cause:?}"
    );
    assert_eq!(cause.line().get(), 7);
    let text = refusal.to_string();
    assert!(text.contains("line 7"), "{text}");
}

#[tokio::test]
async fn a_lost_follow_up_start_answer_asks_the_human_instead() {
    let (_daemon, mut owner, _sinks, source, record, file, _commit) = request_owner(Some(LIST)).await;
    let lead = owner.lead_of(&source).unwrap();
    let answer = FollowUpCompletion {
        source: source.clone(),
        failed: vec![record.clone()],
        record,
        list: FollowUpList::File(file),
        answer: Err(lost_answer().await),
    };
    let task_id = finished_task_id().await;
    let mut notices = observe_notices(&mut owner);
    owner.follow_up_answer_done(Ok((task_id, answer))).await.unwrap();
    drop(deliver_bodies(&mut notices));
    let path = owner.parts.store.home().questions_file(&lead.task, NonZeroU32::MIN);
    let text = std::fs::read_to_string(&path).expect("the lost follow-up start asks the human");
    assert!(
        text.contains("the answer of the follow-up start was lost"),
        "the question keeps the refusal: {text}"
    );
    assert!(text.contains("site"), "{text}");
    assert!(owner.acceptance_question_waits(&lead.task, NonZeroU32::MIN));
    assert_eq!(
        owner.parts.state.find_task(&lead.task).unwrap().member.status(),
        TaskStatus::Questions
    );
}

#[tokio::test]
async fn accepting_a_source_that_is_not_failed_leaves_its_acceptance_alone() {
    let source = team_id(0);
    let original = Acceptance::Accepted {
        at: at(10),
        by: AcceptanceBy::Checks,
    };
    let mut state = team_state();
    state.team_mut(&source).unwrap().record_acceptance(original.clone());
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = daemon.home.root().join("site.log");
    std::fs::write(&log, "site is down\n").unwrap();
    let record = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        "site".parse().unwrap(),
        "a".repeat(40).parse().unwrap(),
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(10),
    );
    let file: RulesFileName = "fix-site.md".parse().unwrap();
    let mut notices = observe_notices(&mut owner);
    owner
        .accept_by_follow_up(&source, &team_id(1), Some((&record, FollowUpList::File(file))))
        .await
        .unwrap();
    assert_eq!(
        owner.parts.state.team(&source).unwrap().acceptance(),
        Some(&original),
        "an accepted source keeps its acceptance"
    );
    assert!(
        deliver_bodies(&mut notices).is_empty(),
        "no started notice is sent for a source that is no longer failed"
    );
}

#[tokio::test]
async fn a_late_follow_up_start_answer_does_not_overwrite_a_non_failed_acceptance() {
    let source = team_id(0);
    let commit: CommitId = "a".repeat(40).parse().unwrap();
    let original = Acceptance::Accepted {
        at: at(10),
        by: AcceptanceBy::Checks,
    };
    let mut state = team_state();
    state.team_mut(&source).unwrap().record_acceptance(original.clone());
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = daemon.home.root().join("site.log");
    std::fs::write(&log, "site is down\n").unwrap();
    let record = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        "site".parse().unwrap(),
        commit,
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(10),
    );
    let answer = FollowUpCompletion {
        source: source.clone(),
        failed: vec![record.clone()],
        record,
        list: FollowUpList::File("fix-site.md".parse().unwrap()),
        answer: Ok(Ok(Reply::Started {
            team: team_id(1),
            tasks: vec![],
            shared: vec![],
        })),
    };
    let task_id = finished_task_id().await;
    let mut notices = observe_notices(&mut owner);
    owner.follow_up_answer_done(Ok((task_id, answer))).await.unwrap();
    assert_eq!(
        owner.parts.state.team(&source).unwrap().acceptance(),
        Some(&original),
        "a late started answer does not overwrite an acceptance that is no longer failed"
    );
    assert!(deliver_bodies(&mut notices).is_empty(), "no started notice is sent");
}

#[tokio::test]
async fn a_missing_c_text_fallback_question_lists_its_failed_checks() {
    let (daemon, mut owner, _sinks, source, _record, _file, commit) = request_owner(None).await;
    let lead = owner.lead_of(&source).unwrap();
    let sidecar = daemon.home.acceptance_question_file(&lead.task);
    std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    let saved = serde_json::json!({
        "number": 1,
        "team": source,
        "commit": commit,
        "checks": ["site"],
        "state": "follow_up",
        "applied": false,
        "refusal": null,
    });
    std::fs::write(&sidecar, serde_json::to_vec_pretty(&saved).unwrap()).unwrap();

    owner.recover_acceptance_questions().await.unwrap();

    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
    assert_eq!(saved["state"], "waiting");
    assert_eq!(saved["checks"], serde_json::json!(["site"]));
    let text = std::fs::read_to_string(daemon.home.questions_file(&lead.task, NonZeroU32::MIN)).unwrap();
    assert!(
        text.contains("- site"),
        "the new question lists the failed check: {text}"
    );
}
