//! Unit tests for publication preparation and error handling.

use std::path::Path;
use std::process::Command as Process;
use std::str::FromStr;
use std::sync::Arc;

use super::*;
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::daemon::owner::rounds::Pulls;
use crate::daemon::owner::rounds::publish::PublishQuestionError;
use crate::daemon::pr::plan_publications;
use agent_core::config::AbsolutePath;
use agent_core::ids::RunId;
use agent_core::state::{CommitId, Findings, Review, ReviewOutcome};
use agent_core::status::{ReviewVerdict, TaskStatus};
use agent_runtime::git::{CommitIdentity, Git};
use serde_json::{Value, json};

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

// Rule: in per-item mode `fold_same_tip` never folds or drops openings at the publication-plan layer.
#[tokio::test]
async fn fold_same_tip_leaves_per_item_openings_untouched() {
    let base = crate::daemon::owner::fixture::pair_state();
    let ours = crate::fixtures::team_id(0);
    let mut team = base.team(&ours).unwrap().clone();
    team.record_publication(agent_core::config::PublicationMode::PerItem);
    let mut state = agent_core::state::State::new();
    state.insert_team(team).unwrap();
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&state).await;
    let lead = Lead {
        repo: crate::fixtures::repo(),
        task: crate::fixtures::task(1),
        agent: "claude-1".parse().unwrap(),
        done: true,
    };
    let plan = vec![
        opening("agents/claude-1/task-1-1.1", &["1.1"]),
        opening("agents/claude-2/task-2-2.1", &["2.1"]),
    ];

    let kept = owner.fold_same_tip(&ours, &lead, plan.clone()).await.unwrap();

    assert_eq!(kept, plan);
    assert!(owner.logged_tip_folds.is_empty());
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

/// Who holds item 1.2 in the carried-work tests.
#[derive(Debug, Clone, Copy)]
enum Holder {
    /// The member `claude-1`, task 2.
    Member,
    /// The coordinator `inv-opus`, task 1, the lead.
    Lead,
}

/// Whether the team of a carried-work test has a merged pull request: item 1.1 merged with PR 1.
#[derive(Debug, Clone, Copy)]
enum Merged {
    /// Item 1.1 is done with PR 1.
    Yes,
    /// No item is done.
    No,
}

/// Whether the round of item 1.2 is still open in a carried-work test.
#[derive(Debug, Clone, Copy)]
enum RoundOf {
    /// The round works on the item.
    Open,
    /// A stop of the team abandoned the round; the item stays in progress.
    Abandoned,
}

/// The branch item 1.2 is worked on in the carried-work tests.
const CARRIED_BRANCH: &str = "agents/claude-1/task-2-1.2";

/// The round of item 1.2 in the carried-work tests.
fn carried_round() -> agent_core::ids::RoundId {
    "round-20261119-090000-crry".parse().unwrap()
}

/// Runs git in `dir` with a fixed identity and returns its trimmed standard output.
fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Test Agent",
            "-c",
            "user.email=agent@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A repository whose `main` carries the only commit of [`CARRIED_BRANCH`] as an equivalent commit.
fn carried_repository() -> (tempfile::TempDir, Git) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let commit = |file: &str| {
        std::fs::write(path.join(file), format!("{file}\n")).unwrap();
        run_git(path, &["add", file]);
        run_git(path, &["commit", "-q", "-m", file]);
        run_git(path, &["rev-parse", "HEAD"])
    };
    run_git(path, &["init", "-q", "-b", "main"]);
    commit("base.txt");
    run_git(path, &["switch", "-q", "-c", CARRIED_BRANCH]);
    let work = commit("work.txt");
    run_git(path, &["switch", "-q", "main"]);
    commit("main.txt");
    run_git(path, &["cherry-pick", &work]);
    let git = Git::new(
        std::str::FromStr::from_str(path.to_str().unwrap()).unwrap(),
        agent_runtime::git::CommitIdentity::new("Test Agent".to_owned(), "agent@example.com".to_owned(), None),
    );
    (dir, git)
}

/// Ends the last run of `task` with DONE and leaves the task waiting.
fn reported_done_by(
    team: &mut agent_core::state::CheckedMut<'_, agent_core::state::Team>,
    task: u32,
    run: u32,
    round: agent_core::ids::RoundId,
) {
    team.begin_run(
        &crate::fixtures::task(task),
        agent_core::state::NewRun {
            id: crate::fixtures::run(run),
            at: crate::fixtures::at(20),
            session: None,
            rounds: vec![round],
        },
    )
    .unwrap();
    let (_, mut member) = team.find_mut(&crate::fixtures::task(task)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(
            crate::fixtures::at(30),
            agent_core::state::RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Done,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
}

/// A team whose lead and member both reported DONE, with item 1.2 in progress with `holder` in its round `round`.
fn carried_state(holder: Holder, merged: Merged, round: RoundOf) -> agent_core::state::State {
    let mut state = crate::fixtures::team_state();
    let team_id = crate::fixtures::team_id(0);
    let mut team = state.team_mut(&team_id).unwrap();
    if matches!(merged, Merged::Yes) {
        let first: ItemId = "1.1".parse().unwrap();
        team.open_round(
            "round-20261119-080000-mrgd".parse().unwrap(),
            Some(first),
            crate::fixtures::at(1),
        )
        .unwrap();
        team.advance_item(
            first,
            ItemPhase::InProgress {
                assignee: "inv-opus".parse().unwrap(),
                branch: crate::fixtures::pr(1).branch,
            },
        )
        .unwrap();
        team.advance_item(
            first,
            ItemPhase::InReview {
                pr: crate::fixtures::pr(1),
                reviews: Vec::new(),
            },
        )
        .unwrap();
        team.item_mut(first)
            .unwrap()
            .complete_merged_by_human(&crate::fixtures::pr(1), crate::fixtures::at(5))
            .unwrap();
    }
    let item: ItemId = "1.2".parse().unwrap();
    team.open_round(carried_round(), Some(item), crate::fixtures::at(10))
        .unwrap();
    team.advance_item(
        item,
        ItemPhase::InProgress {
            assignee: match holder {
                Holder::Member => "claude-1",
                Holder::Lead => "inv-opus",
            }
            .parse()
            .unwrap(),
            branch: CARRIED_BRANCH.parse().unwrap(),
        },
    )
    .unwrap();
    reported_done_by(&mut team, 1, 1, carried_round());
    reported_done_by(&mut team, 2, 2, carried_round());
    if matches!(round, RoundOf::Abandoned) {
        team.close_round(
            &carried_round(),
            crate::fixtures::at(40),
            agent_core::state::RoundEnd::Abandoned,
        )
        .unwrap();
    }
    state
}

/// The items of each list of the classification, in the order `in_base`, `undelivered`, `unjoined`, `own`.
fn lists(split: &NoCommitSplit) -> [Vec<String>; 4] {
    let ids = |list: &[Joining]| list.iter().map(|joining| joining.item.to_string()).collect();
    [
        ids(&split.in_base),
        ids(&split.undelivered),
        ids(&split.unjoined),
        ids(&split.own),
    ]
}

/// Classifies item 1.2 for the lead, task 1, against the `main` of [`carried_repository`].
async fn classify_carried(state: &agent_core::state::State) -> [Vec<String>; 4] {
    let (_daemon, owner, _sinks, _pulls) = owner_of(state).await;
    let (_repository, git) = carried_repository();
    let team = owner.parts.state.team(&crate::fixtures::team_id(0)).unwrap();
    let lead = owner
        .publisher_of(&crate::fixtures::team_id(0), &crate::fixtures::task(1))
        .unwrap();
    let joining = [Joining {
        item: "1.2".parse().unwrap(),
        branch: CARRIED_BRANCH.parse().unwrap(),
    }];
    let base = Revision::Branch("main".parse().unwrap());
    let split = owner
        .classify_no_commit(team, &lead, &joining, (&git, &base))
        .await
        .unwrap();
    lists(&split)
}

#[tokio::test]
async fn carried_work_of_a_done_member_in_an_open_round_is_in_base() {
    let found = classify_carried(&carried_state(Holder::Member, Merged::Yes, RoundOf::Open)).await;
    assert_eq!(found, [vec!["1.2".to_owned()], vec![], vec![], vec![]]);
}

#[tokio::test]
async fn carried_work_without_a_merged_team_pr_is_left_to_the_member_lists() {
    let found = classify_carried(&carried_state(Holder::Member, Merged::No, RoundOf::Open)).await;
    assert_eq!(found, [vec![], vec![], vec!["1.2".to_owned()], vec![]]);
}

#[tokio::test]
async fn carried_work_of_the_leads_own_item_stays_the_leads() {
    let found = classify_carried(&carried_state(Holder::Lead, Merged::Yes, RoundOf::Open)).await;
    assert_eq!(found, [vec![], vec![], vec![], vec!["1.2".to_owned()]]);
}

#[tokio::test]
async fn carried_work_whose_round_a_stop_abandoned_is_not_in_base() {
    let found = classify_carried(&carried_state(Holder::Member, Merged::Yes, RoundOf::Abandoned)).await;
    assert_eq!(found, [vec![], vec![], vec!["1.2".to_owned()], vec![]]);
}

#[tokio::test]
async fn carried_work_delivery_refused_for_an_abandoned_round_leaves_the_item_and_goes_on() {
    let state = carried_state(Holder::Member, Merged::Yes, RoundOf::Abandoned);
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&state).await;
    let team_id = crate::fixtures::team_id(0);
    let mut look = Look::default();

    let delivered = owner
        .deliver_in_base(&team_id, &["1.2".parse().unwrap()], crate::fixtures::at(50), &mut look)
        .await;

    assert!(matches!(delivered, Ok(())), "{delivered:?}");
    let team = owner.parts.state.team(&team_id).unwrap();
    assert!(matches!(
        team.item("1.2".parse().unwrap()).unwrap().phase(),
        ItemPhase::InProgress { .. }
    ));
    let round = team.round(&carried_round()).unwrap();
    assert_eq!(round.ended(), Some(agent_core::state::RoundEnd::Abandoned));
    assert_eq!(round.delivered_by(), None);
}

#[tokio::test]
async fn publication_question_keeps_self_answer_markers_only_for_a_new_file() {
    for existing in [false, true] {
        let (state, team_id) = state_with_waiting_lead();
        let (daemon, owner, _sinks, pulls) = owner_of(&state).await;
        let lead = owner.lead_of(&team_id).unwrap();
        let site = Site {
            pulls: &pulls,
            team: &team_id,
            lead: &lead,
        };
        let plan = plan_publications(owner.parts.state.team(&team_id).unwrap()).unwrap();
        let path = daemon.home.questions_file(&lead.task, n(1));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = "# Questions\n\n## 1. Existing?\n**Verdict:**\n";
        if existing {
            std::fs::write(&path, old).unwrap();
        }
        owner
            .prepare_publish_question_file(site, &plan[0], &path, "refused")
            .await
            .unwrap();
        let asked = daemon.home.questions_asked_file(&lead.task, n(1));
        let checked = daemon.home.questions_checked_since_file(&lead.task, n(1));
        if existing {
            assert_eq!(std::fs::read_to_string(path).unwrap(), old);
            assert!(!asked.exists());
            assert!(!checked.exists());
        } else {
            let text = std::fs::read(path).unwrap();
            assert_ne!(text, [] as [u8; 0]);
            assert_eq!(std::fs::read(asked).unwrap(), text);
            assert!(checked.exists());
        }
    }
}

// ---- try_regraft tests --------------------------------------------------------------------------------------

/// Runs git with `args` in `dir` and returns stdout trimmed.
fn raw_git(dir: &Path, args: &[&str]) -> String {
    let output = Process::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Commits a file in `dir` with a given message using hardcoded author identity.
fn commit_file(dir: &Path, file: &str, content: &str, message: &str) -> String {
    std::fs::write(dir.join(file), content).unwrap();
    raw_git(dir, &["add", file]);
    raw_git(
        dir,
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
    raw_git(dir, &["rev-parse", "HEAD"])
}

/// A git repository in a temporary directory with an identity set up.
struct GitFixture {
    dir: tempfile::TempDir,
    identity: CommitIdentity,
}

impl GitFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        raw_git(dir.path(), &["init", "-q", "-b", "main"]);
        // Create an initial commit so the repo is not empty.
        commit_file(dir.path(), "initial.txt", "initial\n", "Initial commit");
        let identity = CommitIdentity::new("Test Author".to_owned(), "test@example.com".to_owned(), None);
        Self { dir, identity }
    }

    fn git(&self) -> Git {
        let path = AbsolutePath::from_str(self.dir.path().to_str().unwrap()).unwrap();
        Git::new(path, self.identity.clone())
    }

    fn head(&self) -> CommitId {
        raw_git(self.dir.path(), &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn commit(&self, file: &str, content: &str, message: &str) -> CommitId {
        commit_file(self.dir.path(), file, content, message).parse().unwrap()
    }
}

/// Given a published commit `A` and a tip `B` where `B`'s first parent is a rewrite of `A`
/// (same tree, different message), `try_regraft` recreates `B` on top of `A`.
#[tokio::test]
async fn try_regraft_succeeds_when_tree_matches() {
    let fixture = GitFixture::new();
    let git = fixture.git();

    // Published commit A.
    let a = fixture.head();
    let a_tree = git.tree_hash(&a).await.unwrap();

    // Rewrite A to A' with a different message but same tree.
    // Use git commit --amend to keep the same tree.
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--amend",
            "-m",
            "Rewritten message",
            "--allow-empty",
        ],
    );
    let a_prime = fixture.head();
    // Verify A' has the same tree as A.
    assert_eq!(git.tree_hash(&a_prime).await.unwrap(), a_tree);

    // Add a second commit B on top of A'.
    let b = fixture.commit("file.txt", "content\n", "Commit B");

    // try_regraft: published is A, tip is B.
    let result = try_regraft(&git, &a, &b).await.unwrap();
    let new_tip = result.expect("re-grafting should succeed when tree matches");

    // The new tip should be different from B (recreated on top of A).
    assert_ne!(new_tip, b);
    // The new tip's tree should match B's tree.
    let b_meta = git.read_commit_metadata(&b).await.unwrap();
    let new_meta = git.read_commit_metadata(&new_tip).await.unwrap();
    assert_eq!(new_meta.tree, b_meta.tree, "recreated commit should have same tree");
    assert_eq!(
        new_meta.message, b_meta.message,
        "recreated commit should have same message"
    );
    assert_eq!(new_meta.author_name, b_meta.author_name);
}

/// When no commit on the first-parent line shares the published head's tree,
/// `try_regraft` returns `None`.
#[tokio::test]
async fn try_regraft_returns_none_when_tree_does_not_match() {
    let fixture = GitFixture::new();
    let git = fixture.git();

    // Published commit A (the initial commit).
    let a = fixture.head();

    // Rewrite A with a different tree (not just a message change).
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--amend",
            "-m",
            "Rewritten with tree change",
            "--allow-empty",
        ],
    );
    // Add a file to change the tree.
    std::fs::write(fixture.dir.path().join("changed.txt"), "changed\n").unwrap();
    raw_git(fixture.dir.path(), &["add", "changed.txt"]);
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--amend",
            "--no-edit",
        ],
    );
    let a_prime = fixture.head();
    // A' has a different tree than A.
    assert_ne!(git.tree_hash(&a_prime).await.unwrap(), git.tree_hash(&a).await.unwrap());

    // Add a second commit on top of A'.
    let b = fixture.commit("file.txt", "content\n", "Commit B");

    // try_regraft: published is A, tip is B. A's tree is not on the first-parent line
    // because A' replaced it with a different tree.
    let result = try_regraft(&git, &a, &b).await.unwrap();
    assert!(result.is_none(), "re-grafting should return None when no tree matches");
}

// ---- carry: a lead that rewrote a commit the harness pushed --------------------------------------------------

/// A bare `origin` remote for `fixture`, named `origin`. The directory must outlive the test.
fn origin_remote_for(fixture: &GitFixture) -> tempfile::TempDir {
    let origin = tempfile::tempdir().unwrap();
    raw_git(origin.path(), &["init", "-q", "--bare"]);
    let path = origin.path().to_str().unwrap().to_owned();
    raw_git(fixture.dir.path(), &["remote", "add", "origin", &path]);
    origin
}

/// A passed gate record on a clean tree for `tip`.
fn passed_gate_on(fixture: &GitFixture, tip: &CommitId) -> agent_core::state::GateRecord {
    agent_core::state::GateRecord {
        tree: agent_core::state::GateTree::Clean,
        result: agent_core::state::GateResult {
            head: tip.clone(),
            finished_at: "2026-12-05T10:00:00Z".parse().unwrap(),
            outcome: agent_core::state::GateOutcome::Passed,
            log: AbsolutePath::from_str(fixture.dir.path().join("gate.log").to_str().unwrap()).unwrap(),
            check: None,
        },
    }
}

/// A lead's branch `task` with a commit `A` pushed to `origin` and recorded as published by the harness.
async fn pushed_task_branch(fixture: &GitFixture) -> (BranchName, CommitId) {
    raw_git(fixture.dir.path(), &["checkout", "-q", "-b", "task"]);
    let branch: BranchName = "task".parse().unwrap();
    let pushed = fixture.commit("a.txt", "a\n", "Add a");
    raw_git(
        fixture.dir.path(),
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
    fixture.git().adopt_pushed(&branch, &pushed).await.unwrap();
    (branch, pushed)
}

#[tokio::test]
async fn carry_publishes_the_regrafted_tip_of_a_reworded_pushed_commit_as_a_fast_forward() {
    let fixture = GitFixture::new();
    let origin = origin_remote_for(&fixture);
    let (branch, pushed) = pushed_task_branch(&fixture).await;
    // The lead rewords the pushed commit (same tree) and adds one commit; the pass re-grafts it before the gate.
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--amend",
            "-q",
            "-m",
            "Add a, reworded",
        ],
    );
    let tip = fixture.commit("b.txt", "b\n", "Add b");
    let tree_of_tip = raw_git(fixture.dir.path(), &["rev-parse", "HEAD^{tree}"]);
    let new_tip = regraft_rewritten(&fixture.git(), &branch, &tip)
        .await
        .unwrap()
        .expect("a rewrite with the same tree is re-grafted");
    let ready = Ready {
        git: fixture.git(),
        tip: new_tip.clone(),
        record: passed_gate_on(&fixture, &new_tip),
    };
    let branches = agent_core::decide::publish::PublicationBranches {
        task: &branch,
        part: None,
        pr: None,
    };

    let published = carry(
        &ready,
        agent_core::decide::publish::RoundPublication::Item,
        &branches,
        Some(&pushed),
    )
    .await
    .unwrap();

    assert_eq!(published, branch);
    assert_eq!(
        raw_git(origin.path(), &["rev-parse", "task"]),
        new_tip.to_string(),
        "origin takes the re-grafted tip"
    );
    raw_git(
        fixture.dir.path(),
        &["merge-base", "--is-ancestor", &pushed.to_string(), &new_tip.to_string()],
    );
    assert_eq!(raw_git(fixture.dir.path(), &["rev-parse", "HEAD^{tree}"]), tree_of_tip);
}

#[tokio::test]
async fn carry_refuses_a_rewrite_that_changes_the_tree_of_a_pushed_commit() {
    let fixture = GitFixture::new();
    let origin = origin_remote_for(&fixture);
    let (branch, pushed) = pushed_task_branch(&fixture).await;
    // The lead changes the file of the pushed commit: its tree differs from the pushed one.
    std::fs::write(fixture.dir.path().join("a.txt"), "a changed\n").unwrap();
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--amend",
            "-q",
            "-a",
            "-m",
            "Add a, changed",
        ],
    );
    let tip = fixture.commit("b.txt", "b\n", "Add b");
    let ready = Ready {
        git: fixture.git(),
        tip: tip.clone(),
        record: passed_gate_on(&fixture, &tip),
    };
    let branches = agent_core::decide::publish::PublicationBranches {
        task: &branch,
        part: None,
        pr: None,
    };

    let outcome = carry(
        &ready,
        agent_core::decide::publish::RoundPublication::Item,
        &branches,
        Some(&pushed),
    )
    .await;

    assert!(
        matches!(outcome, Err(PublishError::RewrittenBranchRefused { branch: ref refused }) if *refused == branch),
        "a rewrite that changes a pushed tree is refused with the rewritten-branch error"
    );
    assert_eq!(
        raw_git(origin.path(), &["rev-parse", "task"]),
        pushed.to_string(),
        "origin keeps the pushed head"
    );
}

#[tokio::test]
async fn regraft_rewritten_moves_the_branch_onto_the_pushed_head_and_pushes_nothing() {
    let fixture = GitFixture::new();
    let origin = origin_remote_for(&fixture);
    let (branch, pushed) = pushed_task_branch(&fixture).await;
    // The lead rewords the pushed commit (same tree) and adds one commit.
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--amend",
            "-q",
            "-m",
            "Add a, reworded",
        ],
    );
    let tip = fixture.commit("b.txt", "b\n", "Add b");

    let new_tip = regraft_rewritten(&fixture.git(), &branch, &tip)
        .await
        .unwrap()
        .expect("a rewrite with the same tree is re-grafted");

    assert_eq!(
        raw_git(fixture.dir.path(), &["rev-parse", "task"]),
        new_tip.to_string(),
        "the lead's branch moves to the re-grafted tip"
    );
    assert_eq!(
        raw_git(origin.path(), &["rev-parse", "task"]),
        pushed.to_string(),
        "nothing is pushed before the gate has run on the new tip"
    );
}

/// Rewords the commit at `HEAD` of `fixture` with `message`, keeping its tree and its parents.
fn reword_head(fixture: &GitFixture, message: &str) -> CommitId {
    raw_git(
        fixture.dir.path(),
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--amend",
            "-q",
            "-m",
            message,
        ],
    );
    fixture.head()
}

#[tokio::test]
async fn try_regraft_keeps_the_second_parent_of_a_merge_after_the_rewritten_commit() {
    let fixture = GitFixture::new();
    let git = fixture.git();
    let dir = fixture.dir.path();
    let base = fixture.head();
    let pushed = fixture.commit("a.txt", "a\n", "Add a");
    reword_head(&fixture, "Add a, reworded");
    raw_git(dir, &["checkout", "-q", "-b", "side", &base.to_string()]);
    let side = fixture.commit("side.txt", "side\n", "Side");
    raw_git(dir, &["checkout", "-q", "main"]);
    raw_git(
        dir,
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge side",
            "side",
        ],
    );
    let tip = fixture.commit("b.txt", "b\n", "Add b");

    let new_tip = try_regraft(&git, &pushed, &tip)
        .await
        .unwrap()
        .expect("a reworded pushed commit is re-grafted");

    assert_eq!(
        raw_git(dir, &["log", "-1", "--format=%P", &format!("{new_tip}^")]),
        format!("{pushed} {side}"),
        "the recreated merge keeps the branch it merged"
    );
    assert_eq!(
        raw_git(dir, &["rev-parse", &format!("{new_tip}^{{tree}}")]),
        raw_git(dir, &["rev-parse", &format!("{tip}^{{tree}}")])
    );
}

#[tokio::test]
async fn try_regraft_regrafts_when_a_later_commit_restores_the_pushed_tree() {
    let fixture = GitFixture::new();
    let git = fixture.git();
    let dir = fixture.dir.path();
    let pushed = fixture.commit("a.txt", "a\n", "Add a");
    reword_head(&fixture, "Add a, reworded");
    fixture.commit("a.txt", "changed\n", "Change a");
    fixture.commit("a.txt", "a\n", "Revert the change of a");
    let tip = fixture.commit("d.txt", "d\n", "Add d");

    let new_tip = try_regraft(&git, &pushed, &tip)
        .await
        .unwrap()
        .expect("the reworded commit is found below the commit that restores its tree");

    assert_eq!(
        raw_git(dir, &["rev-list", "--count", &format!("{pushed}..{new_tip}")]),
        "3",
        "the three later commits are recreated on the pushed commit"
    );
    assert_eq!(
        raw_git(dir, &["rev-parse", &format!("{new_tip}^{{tree}}")]),
        raw_git(dir, &["rev-parse", &format!("{tip}^{{tree}}")])
    );
}

#[tokio::test]
async fn try_regraft_refuses_the_pushed_tree_on_another_parent() {
    let fixture = GitFixture::new();
    let git = fixture.git();
    let dir = fixture.dir.path();
    let base = fixture.head();
    let pushed = fixture.commit("a.txt", "a\n", "Add a");
    raw_git(dir, &["reset", "-q", "--hard", &base.to_string()]);
    let foreign = fixture.commit("f.txt", "f\n", "Foreign work");
    let moved = raw_git(
        dir,
        &[
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "commit-tree",
            &format!("{pushed}^{{tree}}"),
            "-p",
            &foreign.to_string(),
            "-m",
            "Add a",
        ],
    );
    raw_git(dir, &["reset", "-q", "--hard", &moved]);
    let tip = fixture.commit("b.txt", "b\n", "Add b");

    let result = try_regraft(&git, &pushed, &tip).await;

    assert!(matches!(result, Ok(None)), "{result:?}");
}

#[tokio::test]
async fn regraft_rewritten_leaves_a_dirty_worktree_to_the_gate() {
    let fixture = GitFixture::new();
    let _origin = origin_remote_for(&fixture);
    let (branch, _) = pushed_task_branch(&fixture).await;
    reword_head(&fixture, "Add a, reworded");
    let tip = fixture.commit("b.txt", "b\n", "Add b");
    std::fs::write(fixture.dir.path().join("dirty.txt"), "dirty\n").unwrap();

    let result = regraft_rewritten(&fixture.git(), &branch, &tip).await;

    assert!(matches!(result, Ok(None)), "{result:?}");
    assert_eq!(raw_git(fixture.dir.path(), &["rev-parse", "task"]), tip.to_string());
}

#[tokio::test]
async fn regraft_rewritten_does_not_move_a_branch_that_moved_after_its_tip_was_read() {
    let fixture = GitFixture::new();
    let _origin = origin_remote_for(&fixture);
    let (branch, _) = pushed_task_branch(&fixture).await;
    reword_head(&fixture, "Add a, reworded");
    let tip = fixture.commit("b.txt", "b\n", "Add b");
    let later = fixture.commit("c.txt", "c\n", "Add c");

    let result = regraft_rewritten(&fixture.git(), &branch, &tip).await;

    assert!(
        matches!(
            &result,
            Err(PublishError::Git(GitError::Failed {
                operation: agent_runtime::git::GitOperation::BranchMoveIfTreeClean,
                ..
            }))
        ),
        "{result:?}"
    );
    assert_eq!(raw_git(fixture.dir.path(), &["rev-parse", "task"]), later.to_string());
}

/// Task 2 is woken in the carried round, reads a message and sleeps: its DONE of the round stays the report that counts.
fn slept_in_carried_round(team: &mut agent_core::state::CheckedMut<'_, agent_core::state::Team>) {
    team.begin_run(
        &crate::fixtures::task(2),
        agent_core::state::NewRun {
            id: crate::fixtures::run(3),
            at: crate::fixtures::at(40),
            session: None,
            rounds: vec![carried_round()],
        },
    )
    .unwrap();
    let (_, mut member) = team.find_mut(&crate::fixtures::task(2)).unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(
            crate::fixtures::at(50),
            agent_core::state::RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Sleeping,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
}

#[tokio::test]
async fn carried_work_of_a_done_member_that_slept_afterwards_is_in_base() {
    let mut state = carried_state(Holder::Member, Merged::Yes, RoundOf::Open);
    {
        let mut team = state.team_mut(&crate::fixtures::team_id(0)).unwrap();
        slept_in_carried_round(&mut team);
    }
    let found = classify_carried(&state).await;
    assert_eq!(found, [vec!["1.2".to_owned()], vec![], vec![], vec![]]);
}

/// One finding of `severity` and `status`, numbered `number`.
fn finding(number: u32, severity: &str, status: &str) -> Value {
    json!({
        "number": number,
        "finding": {
            "severity": severity,
            "rule": "TDD-2",
            "place": "src/lib.rs:1",
            "text": "the problem",
            "check": "read src/lib.rs:1"
        },
        "reporter": "inv-r1",
        "pass": 1,
        "status": status
    })
}

/// A findings ledger whose first fix pass is answered with `fixed` and whose explanations are `explanations`.
fn ledger(entries: &Value, explanations: &Value, fixed: &Value, checked_run: Option<&RunId>) -> Findings {
    serde_json::from_value(json!({
        "review_count": 2,
        "disputes": {
            "explanations": explanations,
            "raised": [],
            "answered_pass": 1,
            "bounces": 0,
            "checked_run": checked_run,
            "correction": null
        },
        "verification": { "reviewed_head": null, "lead_message": null, "extra_fix_passes": 0 },
        "entries": entries,
        "opinions": {},
        "fixed": fixed,
        "pending": {},
        "comment": null
    }))
    .unwrap()
}

/// A solo team whose item 1.1 is fixing its first pass with `findings` and whose lead task 1 has the `runs` `(number, start)`
/// completed as DONE.
fn fixing_state(findings: Findings, runs: &[(u32, u32)]) -> agent_core::state::State {
    let mut state = crate::fixtures::solo_state();
    let team_id = crate::fixtures::team_id(0);
    let item: ItemId = "1.1".parse().unwrap();
    let round = "round-20261111-193000-fix1".parse().unwrap();
    let branch: BranchName = "agents/claude-1/task-1-1.1".parse().unwrap();
    let pr = PullRequest {
        number: agent_core::state::PrNumber::new(n(7)),
        branch: branch.clone(),
        opened_at: crate::fixtures::at(10),
    };
    {
        let mut team = state.team_mut(&team_id).unwrap();
        team.open_round(round, Some(item), crate::fixtures::at(1)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: branch.clone(),
            },
        )
        .unwrap();
        let review = Review {
            reviewer: "inv-r1".parse().unwrap(),
            task: crate::fixtures::task(4),
            requested_at: crate::fixtures::at(15),
            outcome: ReviewOutcome::Submitted {
                verdict: ReviewVerdict::RequestChanges,
                at: crate::fixtures::at(20),
            },
        };
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pr.clone(),
                reviews: vec![review],
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::Fixing {
                assignee: "claude-1".parse().unwrap(),
                branch,
                pr,
            },
        )
        .unwrap();
        {
            let mut progress = team.item_mut(item).unwrap();
            progress.start_findings();
            *progress.findings_mut().unwrap() = findings;
        }
        for (index, (number, start)) in runs.iter().enumerate() {
            team.begin_run(
                &crate::fixtures::task(1),
                agent_core::state::NewRun {
                    id: crate::fixtures::run(*number),
                    at: crate::fixtures::at(*start),
                    session: None,
                    rounds: Vec::new(),
                },
            )
            .unwrap();
            let (_, mut member) = team.find_mut(&crate::fixtures::task(1)).unwrap();
            if index > 0 {
                member.transition(TaskStatus::Queued).unwrap();
            }
            member.transition(TaskStatus::Running).unwrap();
            member
                .end_run(
                    crate::fixtures::at(*start + 10),
                    agent_core::state::RunEnd::Reported {
                        outcome: agent_core::status::RunOutcome::Done,
                    },
                )
                .unwrap();
            member.transition(TaskStatus::Waiting).unwrap();
        }
    }
    state
}

/// Writes the description of item 1.1 for `task` with its modification time set to `modified`.
fn write_description(daemon: &Daemon, task: &TaskId, modified: SystemTime) {
    let path = daemon
        .home
        .task_dir(task)
        .join(crate::daemon::pr::description::lead_description_file(Some(
            "1.1".parse().unwrap(),
        )));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "description\n").unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
}

#[tokio::test]
async fn described_unchanged_tip_uses_the_checked_run_when_a_later_run_exists() {
    let judged = crate::fixtures::run(1);
    let findings = ledger(
        &json!([finding(1, "MAJOR", "open")]),
        &json!({}),
        &json!({ "1": [1] }),
        Some(&judged),
    );
    let state = fixing_state(findings, &[(1, 100), (2, 300)]);
    let (daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    write_description(
        &daemon,
        &crate::fixtures::task(1),
        SystemTime::from(crate::fixtures::at(200).as_utc()),
    );

    assert_eq!(
        owner.unchanged_answers(&crate::fixtures::team_id(0), &["1.1".parse().unwrap()]),
        Answers::Described,
        "the description changed after the judged run started and before the later run started"
    );
}

#[tokio::test]
async fn an_unanswered_open_blocker_keeps_a_changed_description_from_verifying() {
    let findings = ledger(
        &json!([finding(1, "MAJOR", "open"), finding(2, "MAJOR", "open")]),
        &json!({}),
        &json!({ "1": [1] }),
        Some(&crate::fixtures::run(1)),
    );
    let state = fixing_state(findings, &[(1, 100)]);
    let (daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    write_description(
        &daemon,
        &crate::fixtures::task(1),
        SystemTime::from(crate::fixtures::at(200).as_utc()),
    );

    assert_eq!(
        owner.unchanged_answers(&crate::fixtures::team_id(0), &["1.1".parse().unwrap()]),
        Answers::Missing,
        "finding 2 is open and neither fixed nor explained"
    );
}

#[tokio::test]
async fn a_mixed_fixed_and_pending_explained_pass_verifies_with_a_changed_description() {
    let findings = ledger(
        &json!([finding(1, "MAJOR", "open"), finding(2, "MAJOR", "open")]),
        &json!({ "2": { "why": "the case is covered elsewhere", "status": "pending", "votes": {} } }),
        &json!({ "1": [1] }),
        Some(&crate::fixtures::run(1)),
    );
    let state = fixing_state(findings, &[(1, 100)]);
    let (daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    write_description(
        &daemon,
        &crate::fixtures::task(1),
        SystemTime::from(crate::fixtures::at(200).as_utc()),
    );

    assert_eq!(
        owner.unchanged_answers(&crate::fixtures::team_id(0), &["1.1".parse().unwrap()]),
        Answers::Described,
        "finding 1 is fixed and finding 2 has a pending explanation"
    );
}

#[tokio::test]
async fn a_description_modified_exactly_when_the_judged_run_started_verifies() {
    let findings = ledger(
        &json!([finding(1, "MAJOR", "open")]),
        &json!({}),
        &json!({ "1": [1] }),
        Some(&crate::fixtures::run(1)),
    );
    let state = fixing_state(findings, &[(1, 100)]);
    let (daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    write_description(
        &daemon,
        &crate::fixtures::task(1),
        SystemTime::from(crate::fixtures::at(100).as_utc()),
    );

    assert_eq!(
        owner.unchanged_answers(&crate::fixtures::team_id(0), &["1.1".parse().unwrap()]),
        Answers::Described,
        "the modification time equals the judged run's start"
    );
}

#[tokio::test]
async fn a_description_modified_before_the_judged_run_started_does_not_verify() {
    let findings = ledger(
        &json!([finding(1, "MAJOR", "open")]),
        &json!({}),
        &json!({ "1": [1] }),
        Some(&crate::fixtures::run(1)),
    );
    let state = fixing_state(findings, &[(1, 100)]);
    let (daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    write_description(
        &daemon,
        &crate::fixtures::task(1),
        SystemTime::from(crate::fixtures::at(99).as_utc()),
    );

    assert_eq!(
        owner.unchanged_answers(&crate::fixtures::team_id(0), &["1.1".parse().unwrap()]),
        Answers::Missing,
        "the modification time is one second before the judged run's start"
    );
}

/// Two member commits squashed into main, with the original head kept by the team's completed item.
fn recorded_squash_publication() -> (tempfile::TempDir, Git, agent_core::state::State) {
    let (dir, git) = carried_repository();
    let path = dir.path();
    run_git(path, &["reset", "--hard", "HEAD~1"]);
    run_git(path, &["switch", "-q", CARRIED_BRANCH]);
    std::fs::write(path.join("second.txt"), "another change\n").unwrap();
    run_git(path, &["add", "second.txt"]);
    run_git(path, &["commit", "-q", "-m", "second change"]);
    let head: CommitId = run_git(path, &["rev-parse", "HEAD"]).parse().unwrap();
    run_git(path, &["switch", "-q", "main"]);
    run_git(path, &["merge", "--squash", CARRIED_BRANCH]);
    run_git(path, &["commit", "-q", "-m", "squashed work"]);
    let merged: CommitId = run_git(path, &["rev-parse", "HEAD"]).parse().unwrap();
    let mut state = carried_state(Holder::Member, Merged::Yes, RoundOf::Open);
    state
        .team_mut(&crate::fixtures::team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .record_merge(&head, Some(&merged))
        .unwrap();
    (dir, git, state)
}

#[tokio::test]
async fn a_recorded_squash_is_classified_as_carried_without_cherry_equivalence() {
    let (dir, git, state) = recorded_squash_publication();
    let (_daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    let team_id = crate::fixtures::team_id(0);
    let team = owner.parts.state.team(&team_id).unwrap();
    let lead = owner.publisher_of(&team_id, &crate::fixtures::task(1)).unwrap();
    let joining = [Joining {
        item: "1.2".parse().unwrap(),
        branch: CARRIED_BRANCH.parse().unwrap(),
    }];
    let base = Revision::Branch("main".parse().unwrap());
    assert!(
        !git.cherry(&base, &Revision::Branch(joining[0].branch.clone()))
            .await
            .unwrap()
            .carried()
    );
    let found = owner
        .classify_no_commit(team, &lead, &joining, (&git, &base))
        .await
        .unwrap();
    assert_eq!(lists(&found), [vec!["1.2".to_owned()], vec![], vec![], vec![]]);

    // A later commit is still undelivered, and the untouched fork point is never inferred as carried work.
    run_git(dir.path(), &["switch", "-q", CARRIED_BRANCH]);
    run_git(dir.path(), &["commit", "--allow-empty", "-q", "-m", "later work"]);
    let found = owner
        .classify_no_commit(team, &lead, &joining, (&git, &base))
        .await
        .unwrap();
    assert_eq!(lists(&found), [vec![], vec![], vec!["1.2".to_owned()], vec![]]);
    run_git(dir.path(), &["reset", "--hard", "main~2"]);
    let found = owner
        .classify_no_commit(team, &lead, &joining, (&git, &base))
        .await
        .unwrap();
    assert_eq!(lists(&found), [vec![], vec![], vec!["1.2".to_owned()], vec![]]);
}

#[tokio::test]
async fn a_recorded_squash_is_not_the_finished_publishers_own_work() {
    let (dir, git, state) = recorded_squash_publication();
    let (_daemon, mut owner, _sinks, pulls) = owner_of(&state).await;
    let team = crate::fixtures::team_id(0);
    let lead = owner.publisher_of(&team, &crate::fixtures::task(1)).unwrap();
    assert!(lead.done);
    let base: CommitId = run_git(dir.path(), &["rev-parse", "main"]).parse().unwrap();
    let tip: CommitId = run_git(dir.path(), &["rev-parse", CARRIED_BRANCH]).parse().unwrap();
    owner.base_tips.open();
    owner.base_tips.keep(&lead.repo, &"main".parse().unwrap(), &base);
    let site = Site {
        pulls: &pulls,
        team: &team,
        lead: &lead,
    };
    let publication = opening(CARRIED_BRANCH, &["1.2"]);
    let found = owner
        .publication_ancestry(site, &publication, &git, &tip)
        .await
        .unwrap();
    assert_eq!(found, (Some(Revision::Commit(base)), false));
    run_git(dir.path(), &["switch", "-q", CARRIED_BRANCH]);
    run_git(dir.path(), &["commit", "--allow-empty", "-q", "-m", "later work"]);
    let tip: CommitId = run_git(dir.path(), &["rev-parse", "HEAD"]).parse().unwrap();
    let found = owner
        .publication_ancestry(site, &publication, &git, &tip)
        .await
        .unwrap();
    assert!(found.1);
}

/// A completed first split part leaves its merge evidence only on its durable round.
fn recorded_split_squash_publication() -> (
    tempfile::TempDir,
    Git,
    agent_core::state::State,
    agent_core::state::MergeReceipt,
) {
    use agent_core::state::split::{PartDefinition, SplitPlan};
    let (dir, git, _) = recorded_squash_publication();
    let receipt = agent_core::state::MergeReceipt {
        pr: crate::fixtures::pr(1),
        head: run_git(dir.path(), &["rev-parse", CARRIED_BRANCH]).parse().unwrap(),
        commit: Some(run_git(dir.path(), &["rev-parse", "main"]).parse().unwrap()),
    };
    let mut state = carried_state(Holder::Member, Merged::No, RoundOf::Open);
    {
        let mut team = state.team_mut(&crate::fixtures::team_id(0)).unwrap();
        let parent = "1.1".parse().unwrap();
        let round: agent_core::ids::RoundId = "round-20261119-100000-splt".parse().unwrap();
        team.open_round(round.clone(), Some(parent), crate::fixtures::at(31))
            .unwrap();
        team.advance_item(
            parent,
            ItemPhase::InProgress {
                assignee: "inv-opus".parse().unwrap(),
                branch: receipt.pr.branch.clone(),
            },
        )
        .unwrap();
        let parts = ["First part", "Second part"]
            .into_iter()
            .map(|title| PartDefinition {
                title: title.into(),
                delivers: "Merged work".into(),
                checks: "cargo test".into(),
                depends_on: Vec::new(),
            })
            .collect();
        team.activate_split(SplitPlan::new(parent, parts).unwrap()).unwrap();
        {
            let mut item = team.item_mut(parent).unwrap();
            item.advance(ItemPhase::InReview {
                pr: receipt.pr.clone(),
                reviews: Vec::new(),
            })
            .unwrap();
            item.complete_merged_by_human(&receipt.pr, crate::fixtures::at(40))
                .unwrap();
            item.record_merge(&receipt.head, receipt.commit.as_ref()).unwrap();
        }
        team.close_round(&round, crate::fixtures::at(41), agent_core::state::RoundEnd::Merged)
            .unwrap();
        assert_eq!(team.item(parent).unwrap().phase(), &ItemPhase::Pending);
        assert_eq!(team.newest_merged_pr(), None);
    }
    let state = serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
    (dir, git, state, receipt)
}

#[tokio::test]
async fn a_completed_split_round_receipt_classifies_recorded_squash_as_carried() {
    let (_dir, git, state, _) = recorded_split_squash_publication();
    let (_daemon, owner, _sinks, _pulls) = owner_of(&state).await;
    let team_id = crate::fixtures::team_id(0);
    let team = owner.parts.state.team(&team_id).unwrap();
    let lead = owner.publisher_of(&team_id, &crate::fixtures::task(1)).unwrap();
    let joining = [Joining {
        item: "1.2".parse().unwrap(),
        branch: CARRIED_BRANCH.parse().unwrap(),
    }];
    let base = Revision::Branch("main".parse().unwrap());
    let tip = Revision::Branch(joining[0].branch.clone());
    assert!(git.is_merged(&tip, &base, team).await.unwrap());
    assert!(!git.cherry(&base, &tip).await.unwrap().carried());
    let found = owner
        .classify_no_commit(team, &lead, &joining, (&git, &base))
        .await
        .unwrap();
    assert_eq!(lists(&found), [vec!["1.2".to_owned()], vec![], vec![], vec![]]);
}

#[tokio::test]
async fn a_completed_split_round_receipt_delivers_carried_work() {
    let (_dir, _git, state, receipt) = recorded_split_squash_publication();
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&state).await;
    let team_id = crate::fixtures::team_id(0);
    let item = "1.2".parse().unwrap();
    owner
        .deliver_in_base(&team_id, &[item], crate::fixtures::at(50), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id).unwrap();
    assert_eq!(team.item(item).unwrap().phase().merge_receipt(), Some(receipt.clone()));
    assert_eq!(team.round(&carried_round()).unwrap().merge_receipt(), Some(&receipt));
}

/// An older merged item and a newer completed split part whose receipt lives on its round.
fn split_round_receipt_after_an_earlier_merge() -> (agent_core::state::State, agent_core::state::MergeReceipt) {
    use agent_core::state::split::{PartDefinition, SplitPlan};
    let mut state = crate::fixtures::team_state();
    let receipt = agent_core::state::MergeReceipt {
        pr: crate::fixtures::pr(2),
        head: "a".repeat(40).parse().unwrap(),
        commit: Some("b".repeat(40).parse().unwrap()),
    };
    {
        let mut team = state.team_mut(&crate::fixtures::team_id(0)).unwrap();
        let earlier = "1.1".parse().unwrap();
        let earlier_round: agent_core::ids::RoundId = "round-20261119-080000-mrgd".parse().unwrap();
        team.open_round(earlier_round.clone(), Some(earlier), crate::fixtures::at(1))
            .unwrap();
        team.advance_item(
            earlier,
            ItemPhase::InProgress {
                assignee: "inv-opus".parse().unwrap(),
                branch: crate::fixtures::pr(1).branch,
            },
        )
        .unwrap();
        team.advance_item(
            earlier,
            ItemPhase::InReview {
                pr: crate::fixtures::pr(1),
                reviews: Vec::new(),
            },
        )
        .unwrap();
        team.item_mut(earlier)
            .unwrap()
            .complete_merged_by_human(&crate::fixtures::pr(1), crate::fixtures::at(5))
            .unwrap();
        team.close_round(
            &earlier_round,
            crate::fixtures::at(5),
            agent_core::state::RoundEnd::Merged,
        )
        .unwrap();

        let parent = "1.2".parse().unwrap();
        let part_round: agent_core::ids::RoundId = "round-20261119-090000-splt".parse().unwrap();
        team.open_round(part_round.clone(), Some(parent), crate::fixtures::at(31))
            .unwrap();
        team.advance_item(
            parent,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: receipt.pr.branch.clone(),
            },
        )
        .unwrap();
        let parts = ["First part", "Second part"]
            .into_iter()
            .map(|title| PartDefinition {
                title: title.into(),
                delivers: "Merged work".into(),
                checks: "cargo test".into(),
                depends_on: Vec::new(),
            })
            .collect();
        team.activate_split(SplitPlan::new(parent, parts).unwrap()).unwrap();
        {
            let mut item = team.item_mut(parent).unwrap();
            item.advance(ItemPhase::InReview {
                pr: receipt.pr.clone(),
                reviews: Vec::new(),
            })
            .unwrap();
            item.complete_merged_by_human(&receipt.pr, crate::fixtures::at(40))
                .unwrap();
            item.record_merge(&receipt.head, receipt.commit.as_ref()).unwrap();
        }
        team.close_round(
            &part_round,
            crate::fixtures::at(41),
            agent_core::state::RoundEnd::Merged,
        )
        .unwrap();
        assert_eq!(team.item(parent).unwrap().phase(), &ItemPhase::Pending);
        assert_eq!(team.newest_merged_pr(), Some(crate::fixtures::pr(1).number));

        let next_round: agent_core::ids::RoundId = "round-20261119-100000-next".parse().unwrap();
        team.open_round(next_round, Some(parent), crate::fixtures::at(45))
            .unwrap();
        team.advance_item(
            parent,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: CARRIED_BRANCH.parse().unwrap(),
            },
        )
        .unwrap();
    }
    (state, receipt)
}

#[tokio::test]
async fn a_newer_split_round_receipt_wins_over_an_earlier_merged_item() {
    let (state, receipt) = split_round_receipt_after_an_earlier_merge();
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&state).await;
    let team_id = crate::fixtures::team_id(0);
    let item = "1.2".parse().unwrap();
    let next_round: agent_core::ids::RoundId = "round-20261119-100000-next".parse().unwrap();
    owner
        .deliver_in_base(&team_id, &[item], crate::fixtures::at(50), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id).unwrap();
    assert_eq!(team.item(item).unwrap().phase().merge_receipt(), Some(receipt.clone()));
    assert_eq!(team.round(&next_round).unwrap().merge_receipt(), Some(&receipt));
}

/// The wait an idle round's publication attempt records, for the round `round-20261230-021358-f4w5`.
async fn recorded_wait_after(held: crate::daemon::owner::rounds::checks::Held) -> Option<Obligation> {
    let (_daemon, mut owner, _sinks, _pulls) = owner_of(&agent_core::state::State::new()).await;
    let round = agent_core::ids::RoundId::from_str("round-20261230-021358-f4w5").unwrap();
    owner.remember_publication_wait(std::slice::from_ref(&round), &Ok(Attempt::Held(held)));
    owner.watch.waits.get(&round).cloned()
}

#[tokio::test]
async fn a_round_whose_census_runs_waits_for_the_harness_gate() {
    let found = recorded_wait_after(crate::daemon::owner::rounds::checks::Held::Census).await;

    assert_eq!(found, Some(Obligation::Gate));
}

#[tokio::test]
async fn a_round_whose_checks_question_is_open_still_waits_for_the_human() {
    let found = recorded_wait_after(crate::daemon::owner::rounds::checks::Held::Waiting).await;

    assert_eq!(found, Some(Obligation::Human));
}
