//! Tests for owner actions after a task's last step.

use std::num::NonZeroU32;

use agent_core::config::PublicationMode;
use agent_core::decide::ladder::Trouble;
use agent_core::questions::QuestionsFile;
use agent_core::state::{Crew, ItemPhase, State, TaskListText, Team, TeamMembers};
use agent_core::state::{IdleCause, MergeMode, NewRun, RunEnd, StopCause};
use agent_core::status::TaskStatus;

use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::run;
use crate::fixtures::{at, member, normal, repo, task, team_id};

use super::LastStepQuestionError;

fn nz(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}

/// Restores a legacy question without exposing branchless construction in production.
fn with_legacy_publish_question(
    team: Team,
    item: agent_core::ids::ItemId,
    task: &agent_core::ids::TaskId,
    number: NonZeroU32,
    at: agent_core::state::Timestamp,
) -> Team {
    let mut fixture = serde_json::to_value(team).unwrap();
    let progress = fixture["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|progress| progress["id"] == serde_json::to_value(item).unwrap())
        .unwrap();
    progress["publish_question"] = serde_json::json!({ "task": task, "number": number, "at": at });
    serde_json::from_value(fixture).unwrap()
}

#[tokio::test]
async fn after_answer_ignores_unrelated_member_and_wrong_question_number() {
    let item_id = "1.1".parse().unwrap();
    let team_i = team_id(1);
    let task_lead = task(1);
    let task_other = task(2);

    let mut team = Team::new(
        team_i.clone(),
        repo(),
        at(0),
        agent_core::state::MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, normal("lead")),
            members: vec![member(2, normal("worker"))],
            workers: vec![],
        })
        .unwrap(),
    );

    team.open_round("round-20261111-153001-test".parse().unwrap(), Some(item_id), at(1))
        .unwrap();

    team.advance_item(
        item_id,
        ItemPhase::InProgress {
            assignee: "lead".parse().unwrap(),
            branch: "agents/lead/task-1-1.1".parse().unwrap(),
        },
    )
    .unwrap();

    team = with_legacy_publish_question(team, item_id, &task_lead, nz(2), at(100));

    let mut state = State::new();
    state.insert_team(team).unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let file = QuestionsFile::parse("# Questions\n\n## 1. Action?\n**Verdict:** b\n").unwrap();

    // 1. Calling after_answer for task_other (worker) must NOT clear item 1.1's question:
    let located_other = owner.locate(&task_other).unwrap();
    let status_other = owner
        .after_answer(&task_other, &located_other, nz(1), &file)
        .expect("after_answer for unrelated member must succeed");
    assert_eq!(
        status_other,
        TaskStatus::Queued,
        "unrelated member without last step question resumes as queued"
    );

    let item = owner.parts.state.team(&team_i).unwrap().item(item_id).unwrap();
    assert!(
        item.publish_question().is_some(),
        "unrelated member answer must not clear publish_question"
    );

    // 2. Calling after_answer for task_lead with WRONG number nz(1) must NOT clear item 1.1's question:
    let located_lead = owner.locate(&task_lead).unwrap();
    let status_wrong_num = owner
        .after_answer(&task_lead, &located_lead, nz(1), &file)
        .expect("after_answer for wrong question number must succeed");
    assert_eq!(
        status_wrong_num,
        TaskStatus::Queued,
        "wrong question number resumes as queued"
    );

    let item = owner.parts.state.team(&team_i).unwrap().item(item_id).unwrap();
    assert!(
        item.publish_question().is_some(),
        "wrong question number must not clear publish_question"
    );

    // 3. Calling after_answer for task_lead with matching question nz(2) and verdict 'b' stops the task:
    let status_matching = owner
        .after_answer(&task_lead, &located_lead, nz(2), &file)
        .expect("after_answer for matching publication question must succeed");
    assert_eq!(
        status_matching,
        TaskStatus::Stopped,
        "matching publication question with verdict 'b' stops task"
    );

    let item = owner.parts.state.team(&team_i).unwrap().item(item_id).unwrap();
    assert!(
        item.publish_question().is_none(),
        "matching publication question answer must clear publish_question"
    );
}

#[tokio::test]
async fn after_answer_clears_retry_timers_only_for_matching_branches() {
    let item_id = "1.1".parse().unwrap();
    let team_i = team_id(1);
    let task_lead = task(1);
    let branch_lead = "agents/lead/task-1-1.1".parse().unwrap();
    let branch_other = "agents/other/task-2".parse().unwrap();

    let mut team = Team::new(
        team_i.clone(),
        repo(),
        at(0),
        agent_core::state::MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        Crew::solo(member(1, normal("lead"))).unwrap(),
    );

    team.open_round("round-20261111-153001-test".parse().unwrap(), Some(item_id), at(1))
        .unwrap();

    team.advance_item(
        item_id,
        ItemPhase::InProgress {
            assignee: "lead".parse().unwrap(),
            branch: branch_lead,
        },
    )
    .unwrap();

    team = with_legacy_publish_question(team, item_id, &task_lead, nz(1), at(100));

    let mut state = State::new();
    state.insert_team(team).unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    // Populate retry timers for both this branch and an unrelated branch in the same team:
    owner
        .watch
        .retry_at
        .insert((team_i.clone(), "agents/lead/task-1-1.1".parse().unwrap()), at(200));
    owner.watch.retry_at.insert((team_i.clone(), branch_other), at(300));

    let located_lead = owner.locate(&task_lead).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Action?\n**Verdict:** a\n").unwrap();

    let status = owner
        .after_answer(&task_lead, &located_lead, nz(1), &file)
        .expect("after_answer for retry must succeed");
    assert_eq!(status, TaskStatus::Queued);

    // Matching branch retry timer was cleared:
    assert!(
        !owner
            .watch
            .retry_at
            .contains_key(&(team_i.clone(), "agents/lead/task-1-1.1".parse().unwrap())),
        "matching branch retry timer must be cleared"
    );

    // Unrelated branch retry timer in same team MUST BE PRESERVED:
    assert!(
        owner
            .watch
            .retry_at
            .contains_key(&(team_i.clone(), "agents/other/task-2".parse().unwrap())),
        "unrelated branch retry timer in same team must NOT be cleared"
    );
}

#[tokio::test]
async fn last_step_question_keeps_self_answer_markers() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    owner
        .put_last_step_question(
            &task(1),
            &("agent".into(), "none".into()),
            agent_core::decide::ladder::Trouble::NoStatus,
            nz(1),
            at(42),
        )
        .await
        .unwrap();
    let text = std::fs::read(daemon.questions_file(1, 1)).unwrap();
    assert_ne!(text, [] as [u8; 0]);
    assert_eq!(
        std::fs::read(daemon.home.questions_asked_file(&task(1), nz(1))).unwrap(),
        text
    );
    assert_eq!(
        std::fs::read_to_string(daemon.home.questions_checked_since_file(&task(1), nz(1))).unwrap(),
        at(42).to_string()
    );
}

/// A team of the lead `claude-1` and its member `claude-2` on a task list without items, published as `publication`,
/// whose member is asked in question 1 after its last step following one run that ended with no status.
fn last_step_member_state(publication: PublicationMode) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
        crew,
    );
    team.record_publication(publication);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(10),
                session: None,
                rounds: vec![],
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .end_run(at(11), RunEnd::NoStatus { exit_code: Some(0) })
        .unwrap();
    state
        .ask_after_last_step(&task(2), Trouble::NoStatus, nz(1), at(12))
        .unwrap();
    state
}

#[tokio::test]
async fn a_stop_answer_in_a_per_item_team_owes_nothing_to_the_lead() {
    let state = last_step_member_state(PublicationMode::PerItem);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Stop?\n**Verdict:** b\n").unwrap();

    let (status, cause) = owner.after_answer_with_cause(&task(2), &located, nz(1), &file).unwrap();

    assert_eq!(status, TaskStatus::Stopped);
    assert_eq!(cause, Some(IdleCause::Stopped(StopCause::Human)));
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert!(!member.owes_lead(), "nothing is owed to the lead");
    assert!(!member.given_to_lead(), "the lead is given nothing");
}

#[tokio::test]
async fn a_stop_answer_in_an_integration_team_with_an_unsandboxed_lead_still_gives_the_work() {
    let state = last_step_member_state(PublicationMode::Integration);
    let daemon = Daemon::new(&state, None);
    daemon.append_config("[sandbox]\nmode = \"off\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Stop?\n**Verdict:** b\n").unwrap();

    let (status, cause) = owner.after_answer_with_cause(&task(2), &located, nz(1), &file).unwrap();

    assert_eq!(status, TaskStatus::Stopped);
    assert_eq!(cause, Some(IdleCause::WorkToLead));
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert!(member.owes_lead(), "the work is owed to the lead");
}

#[tokio::test]
async fn the_last_step_question_of_a_per_item_member_says_the_item_waits_for_the_human() {
    let state = last_step_member_state(PublicationMode::PerItem);
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;

    owner
        .put_last_step_question(
            &task(2),
            &("claude-2".into(), "claude-1".into()),
            Trouble::NoStatus,
            nz(1),
            at(20),
        )
        .await
        .unwrap();

    let text = std::fs::read_to_string(daemon.questions_file(2, 1)).unwrap();
    assert!(text.contains("the lead of this team cannot use a member"), "{text}");
    assert!(!text.contains("goes to its lead"), "{text}");
}

#[tokio::test]
async fn the_last_step_question_of_an_integration_member_with_an_unsandboxed_lead_says_the_work_goes_to_its_lead() {
    let state = last_step_member_state(PublicationMode::Integration);
    let daemon = Daemon::new(&state, None);
    daemon.append_config("[sandbox]\nmode = \"off\"\n");
    let (owner, _sinks) = daemon.bare_owner().await;

    owner
        .put_last_step_question(
            &task(2),
            &("claude-2".into(), "claude-1".into()),
            Trouble::NoStatus,
            nz(1),
            at(20),
        )
        .await
        .unwrap();

    let text = std::fs::read_to_string(daemon.questions_file(2, 1)).unwrap();
    assert!(text.contains("goes to its lead"), "{text}");
    assert!(!text.contains("the lead of this team cannot use a member"), "{text}");
}

#[tokio::test]
async fn the_last_step_question_of_an_absent_task_reports_the_lost_task_and_writes_no_file() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let missing = task(2);

    let error = owner
        .put_last_step_question(
            &missing,
            &("agent".into(), "none".into()),
            Trouble::NoStatus,
            nz(1),
            at(42),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, LastStepQuestionError::LostTask { ref task } if *task == missing));
    assert!(!daemon.questions_file(2, 1).exists(), "no questions file is written");
}
