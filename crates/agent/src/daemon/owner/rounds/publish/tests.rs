//! Unit tests for publication preparation and error handling.

use std::sync::Arc;

use super::*;
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::daemon::owner::rounds::Pulls;
use crate::daemon::owner::rounds::publish::PublishQuestionError;
use crate::daemon::pr::plan_publications;
use agent_core::status::TaskStatus;

fn n(value: u32) -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(value).unwrap()
}

async fn owner_of(state: &agent_core::state::State) -> (Daemon, Owner, Sinks, Pulls) {
    let daemon = Daemon::new(state, None);
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (owner, sinks) = daemon.bare_owner().await;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    (daemon, owner.with_pulls(pulls.clone()), sinks, pulls)
}

fn state_with_waiting_lead() -> (agent_core::state::State, agent_core::ids::TeamId) {
    let mut state = crate::fixtures::solo_state();
    let team_id = crate::fixtures::team_id(0);
    let item: agent_core::ids::ItemId = "1.1".parse().unwrap();
    let round: agent_core::ids::RoundId = "round-20261119-090000-wait".parse().unwrap();
    let branch: agent_core::ids::BranchName = "agents/claude-1/task-1-1.1".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id).unwrap();
        team.open_round(round, Some(item), crate::fixtures::at(10)).unwrap();
        team.advance_item(
            item,
            agent_core::state::ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: branch.clone(),
            },
        )
        .unwrap();
        team.begin_run(
            &crate::fixtures::task(1),
            agent_core::state::NewRun {
                id: crate::fixtures::run(1),
                at: crate::fixtures::at(20),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
        let (_, mut lead) = team.find_mut(&crate::fixtures::task(1)).unwrap();
        lead.transition(TaskStatus::Running).unwrap();
        lead.end_run(
            crate::fixtures::at(30),
            agent_core::state::RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Done,
            },
        )
        .unwrap();
        lead.transition(TaskStatus::Waiting).unwrap();
    }
    (state, team_id)
}

#[test]
fn publish_question_error_display_omits_duplicate_source_formatting() {
    let task = crate::fixtures::task(1);
    let err_var = PublishQuestionError::Variables {
        task: task.clone(),
        source: agent_core::prompt::Variables::new()
            .with("dup", "1")
            .unwrap()
            .with("dup", "2")
            .unwrap_err(),
    };
    assert_eq!(
        err_var.to_string(),
        format!("cannot prepare publication variables for task {task}")
    );

    let err_render = PublishQuestionError::Render {
        task: task.clone(),
        source: agent_runtime::autopilot_prompts::RenderAutopilotTextError::NotLoaded {
            id: agent_core::prompt::AutopilotPrompt::NoticePublishQuestion,
        },
    };
    assert_eq!(
        err_render.to_string(),
        format!("cannot render publication question for task {task}")
    );

    let err_state = PublishQuestionError::State {
        task: task.clone(),
        source: agent_core::state::QuestionError::StillOpen { number: n(1) },
    };
    assert_eq!(
        err_state.to_string(),
        format!("cannot record publication question for task {task}")
    );
}

#[tokio::test]
async fn prepare_publish_question_file_propagates_unreadable_or_corrupt_file_error() {
    let (state, team_id) = state_with_waiting_lead();
    let (daemon, owner, _sinks, pulls) = owner_of(&state).await;
    let lead = owner.lead_of(&team_id).unwrap();
    let site = Site {
        pulls: &pulls,
        team: &team_id,
        lead: &lead,
    };
    let plan = plan_publications(owner.parts.state.team(&team_id).unwrap()).unwrap();
    let publication = &plan[0];

    let questions_file = daemon.home.questions_file(&lead.task, n(1));
    std::fs::create_dir_all(questions_file.parent().unwrap()).unwrap();
    // Write invalid UTF-8 bytes to simulate a corrupt questions file:
    std::fs::write(&questions_file, [0xff, 0xfe, 0xfd]).unwrap();

    let result = owner
        .prepare_publish_question_file(site, publication, &questions_file, "refused")
        .await;
    assert!(
        matches!(
            result,
            Err(PublishQuestionError::Read {
                source: crate::daemon::questions::QuestionsProblem::NotUtf8 { .. },
                ..
            })
        ),
        "must propagate corrupt questions file error instead of overwriting, got: {result:?}"
    );
    // File content must remain unchanged:
    assert_eq!(std::fs::read(&questions_file).unwrap(), [0xff, 0xfe, 0xfd]);
}

#[tokio::test]
async fn prepare_publish_question_file_atomic_no_clobber_reconciles_existing_file() {
    let (state, team_id) = state_with_waiting_lead();
    let (daemon, owner, _sinks, pulls) = owner_of(&state).await;
    let lead = owner.lead_of(&team_id).unwrap();
    let site = Site {
        pulls: &pulls,
        team: &team_id,
        lead: &lead,
    };
    let plan = plan_publications(owner.parts.state.team(&team_id).unwrap()).unwrap();
    let publication = &plan[0];

    let questions_file = daemon.home.questions_file(&lead.task, n(1));
    std::fs::create_dir_all(questions_file.parent().unwrap()).unwrap();
    let pre_existing_content = "# Questions\n\n## 1. Action?\n**Verdict:** a\n\n**ANSWERED**\n";
    std::fs::write(&questions_file, pre_existing_content).unwrap();

    let result = owner
        .prepare_publish_question_file(site, publication, &questions_file, "refused")
        .await;
    assert!(
        matches!(result, Ok(())),
        "must reconcile with existing valid file: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&questions_file).unwrap(),
        pre_existing_content,
        "existing questions file must not be overwritten"
    );
}

#[tokio::test]
async fn prepare_publish_question_file_returns_write_error_on_failure_and_recovers() {
    let (state, team_id) = state_with_waiting_lead();
    let (daemon, owner, _sinks, pulls) = owner_of(&state).await;
    let lead = owner.lead_of(&team_id).unwrap();
    let site = Site {
        pulls: &pulls,
        team: &team_id,
        lead: &lead,
    };
    let plan = plan_publications(owner.parts.state.team(&team_id).unwrap()).unwrap();
    let publication = &plan[0];

    // 1. Write failure when directory is missing / unwritable:
    let unwritable_file = daemon.home.root().join("nonexistent_parent_dir_1234/questions-1.md");
    let result = owner
        .prepare_publish_question_file(site, publication, &unwritable_file, "refused")
        .await;
    assert!(
        matches!(result, Err(PublishQuestionError::Write { .. })),
        "must return Write error on write failure, got: {result:?}"
    );

    // 2. Recoverability: once a valid writable path is used, preparation succeeds:
    let valid_file = daemon.home.questions_file(&lead.task, n(1));
    std::fs::create_dir_all(valid_file.parent().unwrap()).unwrap();
    let recovered = owner
        .prepare_publish_question_file(site, publication, &valid_file, "refused")
        .await;
    assert!(
        matches!(recovered, Ok(())),
        "pending escalation must succeed on valid path: {recovered:?}"
    );
    assert!(valid_file.exists());
    let content = std::fs::read_to_string(&valid_file).unwrap();
    assert!(content.contains("could not be published"));
}

#[tokio::test]
async fn publication_question_notifies_and_transitions_directly_from_waiting_or_failed() {
    for status in [TaskStatus::Waiting, TaskStatus::Failed] {
        let (state, team_id) = state_with_waiting_lead();
        let plan = plan_publications(state.team(&team_id).unwrap()).unwrap();
        let mut json = serde_json::to_value(&state).unwrap();
        json["teams"][0]["crew"]["member"]["status"] = serde_json::to_value(status).unwrap();
        let state = serde_json::from_value(json).unwrap();
        let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
        let lead = owner.lead_of(&team_id).unwrap();
        std::fs::create_dir_all(daemon.home.questions_file(&lead.task, n(1)).parent().unwrap()).unwrap();
        let mut events = owner.parts.events.subscribe();
        let capacity = owner.parts.notices.capacity();
        owner
            .ask_human_publish_failed(
                Site {
                    pulls: &pulls,
                    team: &team_id,
                    lead: &lead,
                },
                &plan[0],
                "refused",
                (4, 3),
                crate::fixtures::at(100),
            )
            .await
            .unwrap();
        assert_eq!(
            owner.parts.state.find_task(&lead.task).unwrap().member.status(),
            TaskStatus::Questions
        );
        assert_eq!(
            owner.parts.notices.capacity(),
            capacity - 1,
            "human notification must be queued"
        );
        let mut statuses = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let EventKind::TaskStatus { status, .. } = event.event {
                statuses.push(status);
            }
        }
        assert_eq!(statuses, [TaskStatus::Questions]);
    }
}

#[tokio::test]
async fn publication_failures_defer_while_the_lead_has_any_open_question() {
    for same_publication in [true, false] {
        let (state, team_id) = state_with_waiting_lead();
        let plan = plan_publications(state.team(&team_id).unwrap()).unwrap();
        let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
        let lead = owner.lead_of(&team_id).unwrap();
        std::fs::create_dir_all(daemon.home.questions_file(&lead.task, n(1)).parent().unwrap()).unwrap();
        let site = Site {
            pulls: &pulls,
            team: &team_id,
            lead: &lead,
        };
        owner
            .ask_human_publish_failed(site, &plan[0], "refused", (4, 3), crate::fixtures::at(100))
            .await
            .unwrap();
        if !same_publication {
            owner
                .each_item(&team_id, &item_ids_of(&plan[0]), |item| {
                    item.clear_publish_question();
                    Ok(())
                })
                .unwrap();
        }
        let before = owner.parts.state.team(&team_id).unwrap().items().to_vec();
        owner
            .publish_failed(
                site,
                &plan[0],
                &PublishError::Lost,
                crate::fixtures::at(101),
                &mut Look::default(),
            )
            .await
            .unwrap();
        assert_eq!(owner.parts.state.team(&team_id).unwrap().items(), before);
        assert!(!daemon.home.questions_file(&lead.task, n(2)).exists());
        assert_eq!(
            owner
                .parts
                .state
                .find_task(&lead.task)
                .unwrap()
                .member
                .open_question()
                .unwrap()
                .number(),
            n(1)
        );
    }
}

#[tokio::test]
async fn publication_retry_clears_only_the_recorded_pr_branch_backoff() {
    let (state, team_id) = state_with_waiting_lead();
    let mut plan = plan_publications(state.team(&team_id).unwrap()).unwrap();
    let destination = "agents/claude-1/task-1-1.1b".parse().unwrap();
    plan[0].head_branch = destination;
    let (daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    let lead = owner.lead_of(&team_id).unwrap();
    std::fs::create_dir_all(daemon.home.questions_file(&lead.task, n(1)).parent().unwrap()).unwrap();
    owner
        .ask_human_publish_failed(
            Site {
                pulls: &pulls,
                team: &team_id,
                lead: &lead,
            },
            &plan[0],
            "refused",
            (4, 3),
            crate::fixtures::at(100),
        )
        .await
        .unwrap();
    let destination_key = (team_id.clone(), plan[0].head_branch.clone());
    let unrelated_key = (team_id.clone(), "agents/claude-1/unrelated".parse().unwrap());
    owner
        .watch
        .retry_at
        .insert(destination_key.clone(), crate::fixtures::at(300));
    owner
        .watch
        .retry_at
        .insert(unrelated_key.clone(), crate::fixtures::at(400));
    let located = owner.locate(&lead.task).unwrap();
    let answer = agent_core::questions::QuestionsFile::parse("# Questions\n\n## 1. Retry?\n**Verdict:** a\n").unwrap();
    assert_eq!(
        owner.after_answer(&lead.task, &located, n(1), &answer).unwrap(),
        TaskStatus::Queued
    );
    assert_eq!(owner.watch.retry_at.get(&destination_key), None);
    assert_eq!(
        owner.watch.retry_at.get(&unrelated_key),
        Some(&crate::fixtures::at(400))
    );
}

#[tokio::test]
async fn the_rounds_of_a_publication_that_wait_for_the_human_are_the_open_ones() {
    let (state, team_id) = state_with_waiting_lead();
    let round: agent_core::ids::RoundId = "round-20261119-090000-wait".parse().unwrap();
    let items = vec!["1.1".to_owned()];
    let (_open_daemon, open, _open_sinks, _) = owner_of(&state).await;
    let mut closed_state = state.clone();
    closed_state
        .team_mut(&team_id)
        .unwrap()
        .close_round(&round, crate::fixtures::at(40), agent_core::state::RoundEnd::Abandoned)
        .unwrap();
    let (_closed_daemon, closed, _closed_sinks, _) = owner_of(&closed_state).await;

    let found = (
        open.open_publication_rounds(&team_id, &items),
        closed.open_publication_rounds(&team_id, &items),
        closed.open_publication_rounds(&team_id, &["9.9".to_owned()]),
    );

    assert_eq!(found, (vec![round], Vec::new(), Vec::new()));
}

#[tokio::test]
async fn a_publication_call_the_stop_ended_counts_no_try_and_asks_nobody() {
    let (state, team_id) = state_with_waiting_lead();
    let plan = plan_publications(state.team(&team_id).unwrap()).unwrap();
    let (_daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    let lead = owner.lead_of(&team_id).unwrap();
    let site = Site {
        pulls: &pulls,
        team: &team_id,
        lead: &lead,
    };
    let before = owner.parts.state.team(&team_id).unwrap().items().to_vec();
    let stopped = PublishError::GitHub(agent_runtime::github::GitHubError::Stopped {
        operation: agent_runtime::github::GitHubOperation::CreatePullRequest,
        attempts: 1,
    });

    owner
        .publish_failed(site, &plan[0], &stopped, crate::fixtures::at(101), &mut Look::default())
        .await
        .unwrap();

    assert_eq!(owner.parts.state.team(&team_id).unwrap().items(), before);
}

/// The publication that opens a pull request on `head` for `items`, each from a branch of its own.
fn opening(head: &str, items: &[&str]) -> Publication {
    Publication {
        head_branch: head.parse().unwrap(),
        publisher: crate::fixtures::task(1),
        publish: Publish::Open {
            items: items
                .iter()
                .map(|item| Joining {
                    item: item.parse().unwrap(),
                    branch: format!("agents/claude-2/task-2-{item}").parse().unwrap(),
                })
                .collect(),
        },
    }
}

/// The commit whose identifier is `digit` forty times.
fn commit(digit: char) -> CommitId {
    std::iter::repeat_n(digit, 40).collect::<String>().parse().unwrap()
}

/// The items of `publication` that open a pull request, as text.
fn opened(publication: &Publication) -> Vec<String> {
    match &publication.publish {
        Publish::Open { items } => items.iter().map(|join| join.item.to_string()).collect(),
        Publish::Update { .. } => Vec::new(),
    }
}

// Rule (4.1 R1): of two publications at one tip, the one on the team branch is kept, also when it is planned second, and
// it takes the items of the other.
#[test]
fn fold_by_tip_keeps_the_team_branch_planned_second() {
    let team: BranchName = "agents/lead/task-1".parse().unwrap();
    let plan = vec![
        opening("agents/lead/task-1-1.1", &["1.1"]),
        opening("agents/lead/task-1", &["2.1"]),
    ];

    let (kept, folds) = fold_by_tip(plan, &[Some(commit('a')), Some(commit('a'))], Some(&team), &[]);

    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].head_branch, team);
    assert_eq!(opened(&kept[0]), ["2.1", "1.1"]);
    assert_eq!(
        folds,
        [TipFold {
            tip: commit('a'),
            items: vec!["1.1".parse().unwrap()],
            into: team,
        }]
    );
}

// Rule (4.1 R1): without a team branch among them, the first planned is kept, and an item both carry is listed once.
#[test]
fn fold_by_tip_keeps_the_first_planned_and_lists_an_item_once() {
    let plan = vec![
        opening("agents/lead/task-1-1.1", &["1.1"]),
        opening("agents/lead/task-1-2.1", &["2.1", "1.1"]),
    ];

    let (kept, folds) = fold_by_tip(plan, &[Some(commit('a')), Some(commit('a'))], None, &[]);

    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].head_branch.as_str(), "agents/lead/task-1-1.1");
    assert_eq!(opened(&kept[0]), ["1.1", "2.1"]);
    assert_eq!(folds.len(), 1);
}

// Rule (4.1 R1, R4): an update and a branch whose tip cannot be read are published as planned, and different tips are
// not folded.
#[test]
fn fold_by_tip_leaves_updates_unread_tips_and_different_tips_alone() {
    let update = Publication {
        head_branch: "agents/lead/task-1".parse().unwrap(),
        publisher: crate::fixtures::task(1),
        publish: Publish::Update {
            pr: PullRequest {
                number: agent_core::state::PrNumber::new(n(7)),
                branch: "agents/lead/task-1".parse().unwrap(),
                opened_at: crate::fixtures::at(100),
            },
            fixing: vec!["1.1".parse().unwrap()],
            joining: Vec::new(),
        },
    };
    let plan = vec![
        update,
        opening("agents/lead/task-1-2.1", &["2.1"]),
        opening("agents/lead/task-1-3.1", &["3.1"]),
        opening("agents/lead/task-1-4.1", &["4.1"]),
    ];

    let (kept, folds) = fold_by_tip(
        plan.clone(),
        &[None, Some(commit('a')), None, Some(commit('b'))],
        None,
        &[],
    );

    assert_eq!(kept, plan);
    assert_eq!(folds, []);
}

// Rule (4.1 R2): a publication at the tip of a branch in review is dropped, and its items are told as in that branch.
#[test]
fn fold_by_tip_drops_a_publication_at_the_tip_of_a_branch_in_review() {
    let review: BranchName = "agents/lead/task-1".parse().unwrap();
    let plan = vec![opening("agents/lead/task-1-2.1", &["2.1"])];

    let (kept, folds) = fold_by_tip(plan, &[Some(commit('a'))], None, &[(commit('a'), review.clone())]);

    assert_eq!(kept, []);
    assert_eq!(
        folds,
        [TipFold {
            tip: commit('a'),
            items: vec!["2.1".parse().unwrap()],
            into: review,
        }]
    );
}

// Finding 4 of PR #587: a plan with nothing to open forgets the team's logged same-tip pairs, so that a tip that comes back
// later is logged again; the pairs of other teams stay.
#[tokio::test]
async fn a_plan_without_an_opening_forgets_the_teams_logged_tips() {
    let state = crate::daemon::owner::fixture::pair_state();
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&state).await;
    let (ours, other) = (crate::fixtures::team_id(0), crate::fixtures::team_id(1));
    owner
        .logged_tip_folds
        .extend([(ours.clone(), commit('a')), (other.clone(), commit('a'))]);
    let lead = Lead {
        repo: crate::fixtures::repo(),
        task: crate::fixtures::task(1),
        agent: "claude-1".parse().unwrap(),
        done: true,
    };

    let plan = owner.fold_same_tip(&ours, &lead, Vec::new()).await.unwrap();

    assert_eq!(plan, []);
    assert_eq!(owner.logged_tip_folds, HashSet::from([(other, commit('a'))]));
}

#[tokio::test]
async fn publisher_of_builds_lead_for_any_crew_member_and_rejects_unknown_team_or_task() {
    let mut state = crate::fixtures::team_state();
    let team = crate::fixtures::team_id(0);
    {
        let mut found = state.team_mut(&team).unwrap();
        found
            .begin_run(
                &crate::fixtures::task(1),
                agent_core::state::NewRun {
                    id: crate::fixtures::run(1),
                    at: crate::fixtures::at(10),
                    session: None,
                    rounds: Vec::new(),
                },
            )
            .unwrap();
        let (_, mut lead) = found.find_mut(&crate::fixtures::task(1)).unwrap();
        lead.end_run(
            crate::fixtures::at(20),
            agent_core::state::RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Done,
            },
        )
        .unwrap();
    }
    let (_daemon, owner, _sinks, _pulls) = owner_of(&state).await;

    let lead = owner.publisher_of(&team, &crate::fixtures::task(1)).unwrap();
    assert_eq!(lead.repo, crate::fixtures::repo());
    assert_eq!(lead.task, crate::fixtures::task(1));
    assert_eq!(lead.agent.as_str(), "inv-opus");
    assert!(lead.done);

    let member = owner.publisher_of(&team, &crate::fixtures::task(2)).unwrap();
    assert_eq!(member.repo, crate::fixtures::repo());
    assert_eq!(member.task, crate::fixtures::task(2));
    assert_eq!(member.agent.as_str(), "claude-1");
    assert!(!member.done);

    let missing_team = crate::fixtures::team_id(9);
    assert!(matches!(
        owner.publisher_of(&missing_team, &crate::fixtures::task(1)),
        Err(OwnerError::LostTeam { team }) if team == missing_team
    ));

    let missing_task = crate::fixtures::task(9);
    assert!(matches!(
        owner.publisher_of(&team, &missing_task),
        Err(OwnerError::LostTask { task }) if task == missing_task
    ));
}
