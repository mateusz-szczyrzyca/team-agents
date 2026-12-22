//! The human's answer to a stage question at the fix-pass limit: the question, the allowance renewed by a refusal, the
//! merge after an allowed answer, and the answer after a restart. Restored from the deferred tests of part 4.1a.

use std::num::NonZeroU32;

use agent_core::config::StageName;
use agent_core::ids::TaskId;
use agent_core::review_findings::Report;
use agent_core::state::{ItemPhase, MergeMode, StageCheckRecord};
use agent_core::state::{StageQuestion, StageQuestionState};

use super::rig::{ONE, Rig, investigator, normal};

use std::num::NonZeroI32;
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::AbsolutePath;
use agent_core::ids::ItemId;
use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::Verdict;
use agent_core::state::{CommitId, PrNumber, PullRequest, SecurityCheckState, SecurityState, StageCheckResult, State};
use agent_core::status::{ReviewVerdict, TaskStatus};

use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, answers};
use crate::daemon::owner::rounds::{Look, Pulls};
use crate::fixtures::{at, task, team_id, team_state};

/// A rules file with one `after_pr_published` check `name` that runs `script`.
fn after_publish_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!("[repo.stages]\nafter_pr_published = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n")
}
/// A rig whose lead commits the item and then fixes it once, with the given `fix_passes` limit.
async fn fixing_rig(fix_passes: u32) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator(
                "inv-r1",
                "done:VERDICT: APPROVE\\nSUMMARY: fine,verify:VERDICT: APPROVE\\nSUMMARY: fixed",
            ),
            investigator(
                "inv-r2",
                "done:VERDICT: APPROVE\\nSUMMARY: fine,verify:VERDICT: APPROVE\\nSUMMARY: fixed",
            ),
        ],
        fix_passes,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}
/// Answers question `number` of `task` with `text` through the socket, as `agent answer` does.
async fn answer(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text(text).unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// The pulls of a bare owner, with the real prompts.
async fn pulls_of(owner: &Owner) -> Pulls {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    Pulls {
        texts: Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        checks: Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        settings: agent_runtime::github::GitHubSettings::default(),
        token: agent_core::config::Secret::try_from("invented-test-token".to_owned()).unwrap(),
        trusted: vec![],
    }
}
/// A state with one or two approved items on pull request #1.
fn approved_state(two_items: bool) -> State {
    let mut state = team_state();
    let branch: agent_core::ids::BranchName = "security-topic".parse().unwrap();
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::MIN),
        branch: branch.clone(),
        opened_at: at(1),
    };
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let ids: &[&str] = if two_items { &["1.1", "1.2"] } else { &["1.1"] };
        for (position, id) in ids.iter().enumerate() {
            let id: ItemId = id.parse().unwrap();
            let round = format!("round-20261219-09000{position}-test");
            team.open_round(round.parse().unwrap(), Some(id), at(0)).unwrap();
            team.advance_item(
                id,
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: branch.clone(),
                },
            )
            .unwrap();
            team.advance_item(
                id,
                ItemPhase::InReview {
                    pr: pr.clone(),
                    reviews: vec![agent_core::state::Review {
                        reviewer: "inv-codex".parse().unwrap(),
                        task: task(4),
                        requested_at: at(1),
                        outcome: agent_core::state::ReviewOutcome::Pending,
                    }],
                },
            )
            .unwrap();
            let reviews = {
                let mut item = team.item_mut(id).unwrap();
                item.submit_review(&task(4), ReviewVerdict::Approve, at(2)).unwrap();
                let ItemPhase::InReview { reviews, .. } = item.phase() else {
                    panic!("review phase")
                };
                reviews.clone()
            };
            team.advance_item(
                id,
                ItemPhase::Approved {
                    pr: pr.clone(),
                    reviews,
                },
            )
            .unwrap();
        }
    }
    state
}

/// A daemon with approved item(s), a passed security verdict, an `after_pr_published` check `links` and the reviewed
/// tip of the branch.
async fn stage_owner(
    fix_passes: u32,
    two_items: bool,
) -> (Daemon, Owner, crate::daemon::owner::fixture::Sinks, CommitId) {
    let daemon = Daemon::new(&approved_state(two_items), None);
    daemon.configure(&format!(
        "[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n[review]\nfix_passes = {fix_passes}\n"
    ));
    std::fs::write(daemon.home.root().join("threats.md"), "Read every changed path.").unwrap();
    let rules = daemon.home.rules_dir();
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("team-agents.toml"),
        "[repo.stages]\nafter_pr_published = [{ name = \"links\", run = [\"true\"] }]\n",
    )
    .unwrap();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "security-topic", None, "fixture\n");
    super::rig::git(&checkout, &["branch", "main"]);
    let tip: CommitId = super::rig::git(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    super::rig::git(
        &checkout,
        &[
            "update-ref",
            "refs/team-agents/reviewed/security-topic",
            &tip.to_string(),
        ],
    );
    daemon.clock.advance(time::Duration::seconds(10));
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    let ids: &[&str] = if two_items { &["1.1", "1.2"] } else { &["1.1"] };
    for id in ids {
        owner
            .parts
            .state
            .team_mut(&team_id(0))
            .unwrap()
            .item_mut(id.parse().unwrap())
            .unwrap()
            .set_security_check(SecurityCheckState {
                tip: tip.clone(),
                task: Some(task(20)),
                agent: Some("inv-1".parse().unwrap()),
                state: SecurityState::Passed,
            });
    }
    (daemon, owner, sinks, tip)
}

/// Saves one failed `after_pr_published` check `links` at `tip`, with `log_text` as its log.
async fn save_failed_check(owner: &Owner, tip: &CommitId, log_text: &str) {
    let log = owner.parts.store.home().root().join("links.log");
    std::fs::write(&log, log_text).unwrap();
    let record = StageCheckRecord::new(
        StageName::AfterPrPublished,
        "links".parse().unwrap(),
        tip.clone(),
        StageCheckResult::Failed {
            exit_code: NonZeroI32::new(1).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(5),
    );
    owner.parts.store.save_stage_records(&task(1), &[record]).await.unwrap();
}

/// The approved pull request of the fixture's items.
fn approved_pr(owner: &Owner) -> PullRequest {
    match owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
    {
        ItemPhase::Approved { pr, .. } => pr.clone(),
        other => panic!("item 1.1 is approved: {other:?}"),
    }
}
#[tokio::test]
async fn at_the_fix_pass_limit_a_failed_check_asks_the_human() {
    let mut rig = fixing_rig(1).await;
    rig.write_rules(&after_publish_rules("always-fails", "echo 'still broken'; exit 1"));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let question = rig.home.questions_file(&lead, NonZeroU32::MIN);

    rig.wait_for("the stage failure question", || question.exists()).await;
    let text = std::fs::read_to_string(&question).unwrap();
    let merged = rig.github.pulls()[0].merged;
    rig.stop().await.unwrap();

    assert!(!merged, "the fix-pass limit must not merge");
    assert!(text.contains("after_pr_published"), "{text}");
    assert!(text.contains("always-fails"), "{text}");
    assert!(text.contains("fix-pass limit"), "{text}");
}

#[tokio::test]
async fn a_refused_stage_question_at_the_limit_starts_a_renewed_fix_pass_with_its_output() {
    let mut rig = fixing_rig(1).await;
    let script = "printf 'first line\\nlast line of check output\\n'; exit 1";
    rig.write_rules(&after_publish_rules("always-fails", script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let question = rig.home.questions_file(&lead, NonZeroU32::MIN);

    rig.wait_for("the stage failure question", || question.exists()).await;
    rig.state_where("the lead to wait for the stage question", |state| {
        state
            .find_task(&lead)
            .is_some_and(|found| found.member.status() == TaskStatus::Questions)
    })
    .await;
    answer(&rig, &lead, 1, "b").await;
    rig.item_where("1.1", "fixing again", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let prompt = rig.prompt(&lead, 3).await;
    let merged = rig.github.pulls()[0].merged;
    rig.stop().await.unwrap();

    assert!(!merged, "a refused stage check must not merge");
    assert!(
        prompt.contains("The after_pr_published check always-fails of this repository failed at"),
        "{prompt}"
    );
    assert!(prompt.contains("last line of check output"), "{prompt}");
}

#[tokio::test]
async fn an_allowed_stage_question_at_the_limit_merges_multi_item_and_preserves_security_verdicts() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, true).await;
    save_failed_check(&owner, &tip, "still broken\nlast line of check output\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap(), "1.2".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();

    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    assert_eq!(
        owner.parts.state.find_task(&lead.task).unwrap().member.status(),
        TaskStatus::Questions
    );
    let reply = owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.task.clone(),
                number: NonZeroU32::MIN,
                answers: answers(&[(1, "a")]),
            },
        )
        .await
        .unwrap();
    assert!(reply.is_ok(), "{reply:?}");

    for id in &items {
        let item = owner.parts.state.team(&team).unwrap().item(*id).unwrap();
        assert_eq!(
            item.security.as_ref().map(|check| &check.state),
            Some(&SecurityState::Passed),
            "the stage question keeps the security verdict of item {id}"
        );
        assert!(
            matches!(item.phase(), ItemPhase::Approved { .. }),
            "allowing starts no fix pass: {:?}",
            item.phase()
        );
    }
    assert!(owner.security_merge_ready(&team, &items, &tip));
    assert!(
        owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap(),
        "allowing lets the merge proceed"
    );
}

#[tokio::test]
async fn a_stage_question_survives_a_restart_and_keeps_the_security_verdict() {
    let (daemon, mut owner, sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();
    let reply = owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.task.clone(),
                number: NonZeroU32::MIN,
                answers: answers(&[(1, "a")]),
            },
        )
        .await
        .unwrap();
    assert!(reply.is_ok(), "{reply:?}");

    let item = owner.parts.state.team(&team).unwrap().item(items[0]).unwrap();
    assert_eq!(
        item.security.as_ref().map(|check| &check.state),
        Some(&SecurityState::Passed),
        "the restart keeps the security verdict"
    );
    assert!(owner.security_merge_ready(&team, &items, &tip));
    let pulls = owner.pulls.clone().unwrap();
    assert!(
        owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap(),
        "the allowed answer survives the restart"
    );
}

#[tokio::test]
async fn a_refusal_given_before_a_restart_is_applied_once_after_it() {
    let (daemon, owner, sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let question = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[question])
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    let item = owner
        .parts
        .state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap();
    assert!(
        matches!(item.phase(), ItemPhase::Fixing { .. }),
        "the refusal given before the restart starts its fix pass: {:?}",
        item.phase()
    );
    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert!(saved[0].applied, "the refusal is marked applied");
}

/// The allowance the refusals of item `id` renewed, read from its findings ledger.
fn renewed_allowance(owner: &Owner, id: &str) -> u32 {
    owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item(id.parse().unwrap())
        .unwrap()
        .findings()
        .and_then(|ledger| ledger.verification())
        .map_or(0, |context| context.extra_fix_passes)
}

#[tokio::test]
async fn a_restart_after_the_answer_was_recorded_settles_the_waiting_question() {
    let (daemon, mut owner, sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    let reply = owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.task.clone(),
                number: NonZeroU32::MIN,
                answers: answers(&[(1, "a")]),
            },
        )
        .await
        .unwrap();
    assert!(reply.is_ok(), "{reply:?}");
    // The crash between the recorded answer and its sidecar: the sidecar still says it waits.
    let mut questions = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    questions[0].state = StageQuestionState::Waiting;
    questions[0].applied = false;
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &questions)
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert_eq!(
        saved[0].state,
        StageQuestionState::Allowed,
        "the answer recorded in the questions file settles the waiting question after a restart"
    );
    assert!(saved[0].applied, "the settled answer is applied");
}

#[tokio::test]
async fn a_waiting_question_that_was_never_recorded_is_dropped_at_restart_and_asked_again() {
    let (daemon, owner, sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    // The crash before the lead recorded the question: only the sidecar exists.
    let question = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: items.clone(),
        report: Report::default(),
        state: StageQuestionState::Waiting,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[question])
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();
    assert!(
        owner.stage_question_at(&lead.task, &tip).is_none(),
        "a question the lead never recorded does not suppress asking"
    );
    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    assert!(
        owner
            .stage_question_at(&lead.task, &tip)
            .is_some_and(|question| question.state == StageQuestionState::Waiting),
        "the check asks the human again"
    );
    let found = owner.parts.state.find_task(&lead.task).unwrap();
    assert!(
        found
            .member
            .questions()
            .iter()
            .any(agent_core::state::Question::is_open),
        "the lead has an open question"
    );
}

#[tokio::test]
async fn a_refusal_replayed_after_its_fix_pass_started_renews_the_allowance_once() {
    let (daemon, mut owner, sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let pr = approved_pr(&owner);
    // Only a rotating ledger carries an allowance; a legacy PR renews nothing. The state is saved for the restart.
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        item.start_findings();
        *item.findings_mut().unwrap() = agent_core::state::Findings::verifying(agent_core::config::ReviewCount::TWO);
    }
    owner.parts.store.save(&owner.parts.state).await.unwrap();
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[refused])
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();
    let first = renewed_allowance(&owner, "1.1");
    // The crash after the fix pass was saved and before the answer was marked applied.
    let mut questions = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    questions[0].applied = false;
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &questions)
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner
        .recover_stage_questions()
        .await
        .expect("the replayed refusal does not abort the recovery");

    assert_eq!(first, 1, "the refusal renews the allowance once");
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        first,
        "the replay renews nothing again"
    );
    let item = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap();
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
}

#[tokio::test]
async fn a_refusal_that_cannot_go_back_is_not_applied_and_renews_nothing() {
    let (daemon, owner, sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let pr = approved_pr(&owner);
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[refused])
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert!(
        !saved[0].applied,
        "a refusal that started no fix pass is not applied yet"
    );
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        0,
        "no allowance is renewed without a fix pass"
    );
    let item = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap();
    assert!(matches!(item.phase(), ItemPhase::Approved { .. }), "{:?}", item.phase());
}

/// Merges item `1.1` of the fixture's team on GitHub: it leaves its approval for `Done`.
fn leave_approval(owner: &mut Owner, pr: &PullRequest) {
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse().unwrap(),
            ItemPhase::Done {
                completion: agent_core::state::Completion::Merged {
                    pr: pr.clone(),
                    at: at(6),
                },
            },
        )
        .unwrap();
}

#[tokio::test]
async fn a_refusal_of_an_item_that_left_its_approval_is_applied_and_recovery_goes_on() {
    let (daemon, mut owner, sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let pr = approved_pr(&owner);
    leave_approval(&mut owner, &pr);
    owner.save().await.unwrap();
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[refused])
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert!(
        saved[0].applied,
        "a refusal with nothing to send back is applied: {:?}",
        saved[0]
    );
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        0,
        "no allowance is renewed for an item that left its approval"
    );
}

#[tokio::test]
async fn a_refusal_with_no_member_free_to_fix_stays_unapplied_and_the_merge_path_sends_it_back() {
    let (daemon, mut owner, sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    // A per-item team whose approved branch names no task: no member holds the item to fix it.
    publish_per_item(&mut owner, true);
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[refused])
        .await
        .unwrap();
    owner.save().await.unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert!(
        !saved[0].applied,
        "a refusal that started no fix pass is not applied: {:?}",
        saved[0]
    );
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        0,
        "no allowance is renewed without a fix pass"
    );

    // A member can take the fix again: the next look at the merge sends the item back.
    publish_per_item(&mut owner, false);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let ready = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await
        .unwrap();
    drop(sinks);

    assert!(!ready, "a refused check never lets the merge go on");
    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert!(
        saved[0].applied,
        "the refusal is applied once the item went back: {:?}",
        saved[0]
    );
    let item = owner.parts.state.team(&team).unwrap().item(items[0]).unwrap();
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
}

/// Sets the publication of the fixture's team to per item or integration, through its state file's own key: the
/// team's mode is chosen when it is created, so a test changes what the file says.
fn publish_per_item(owner: &mut Owner, per_item: bool) {
    let mut value = serde_json::to_value(&owner.parts.state).unwrap();
    let team = value["teams"][0].as_object_mut().unwrap();
    if per_item {
        team.insert("publication".to_owned(), serde_json::json!("per-item"));
    } else {
        team.remove("publication");
    }
    owner.parts.state = serde_json::from_value(value).unwrap();
}

#[tokio::test]
async fn an_allowed_stage_question_merges_without_giving_the_lead_a_new_run() {
    let mut rig = fixing_rig(1).await;
    rig.write_rules(&after_publish_rules("always-fails", "echo 'still broken'; exit 1"));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let question = rig.home.questions_file(&lead, NonZeroU32::MIN);

    rig.wait_for("the stage failure question", || question.exists()).await;
    rig.state_where("the lead to wait for the stage question", |state| {
        state
            .find_task(&lead)
            .is_some_and(|found| found.member.status() == TaskStatus::Questions)
    })
    .await;
    let runs_before = rig.runs(&lead);
    answer(&rig, &lead, 1, "a").await;
    rig.wait_for("the pull request to merge", || rig.github.pulls()[0].merged)
        .await;
    rig.state_where("the lead to finish after the merge", |state| {
        state
            .find_task(&lead)
            .is_some_and(|found| found.member.status() == TaskStatus::Done)
    })
    .await;
    let runs_after = rig.runs(&lead);
    rig.stop().await.unwrap();

    assert_eq!(
        runs_after, runs_before,
        "an allowed stage question returns the lead to where it was, with no run of its own"
    );
}

#[tokio::test]
async fn a_stage_question_already_applied_renews_nothing_and_sends_nothing_back() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let applied = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: true,
    };
    let located = owner.locate(&lead.task).unwrap();

    owner.apply_stage_answer(&located, &lead.task, applied).await.unwrap();

    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        0,
        "an applied refusal renews no allowance again"
    );
    let item = owner
        .parts
        .state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap();
    assert!(matches!(item.phase(), ItemPhase::Approved { .. }), "{:?}", item.phase());
}

#[tokio::test]
async fn a_stage_question_is_not_put_to_a_lead_that_is_still_running() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    {
        let (_, mut member) = owner.member_mut(&lead.task).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }

    let ready = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await
        .unwrap();

    assert!(!ready, "a failed check holds the merge");
    assert!(
        owner.stage_question_at(&lead.task, &tip).is_none(),
        "no stage question is kept while the lead runs"
    );
    let status = owner.parts.state.find_task(&lead.task).unwrap().member.status();
    assert_eq!(
        status,
        TaskStatus::Running,
        "the running lead keeps its status until its run ends"
    );
}

#[tokio::test]
async fn a_refusal_kept_under_a_member_publisher_is_recovered_at_restart_under_its_own_task() {
    let (daemon, mut owner, sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let pr = approved_pr(&owner);
    // The item has a verification ledger, so that its one renewal is visible.
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        item.start_findings();
        *item.findings_mut().unwrap() = agent_core::state::Findings::verifying(agent_core::config::ReviewCount::TWO);
    }
    // The member task of the crew that published the pull request asked the question, not the lead.
    let member = task(2);
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&member, &[refused])
        .await
        .unwrap();
    owner.save().await.unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    let saved = owner.parts.store.load_stage_questions(&member).await.unwrap();
    assert!(
        saved[0].applied,
        "a refusal of a member publisher is applied at restart: {:?}",
        saved[0]
    );
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        1,
        "the item of the member publisher's question gets its one renewal"
    );
}

#[tokio::test]
async fn a_refusal_of_an_older_tip_is_not_replayed_on_an_item_reviewed_at_a_newer_tip() {
    let (daemon, mut owner, sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let pr = approved_pr(&owner);
    // The item was approved again at a newer tip before the restart; its security check still names the old tip.
    let newer: CommitId = "1111111111111111111111111111111111111111".parse().unwrap();
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        item.start_findings();
        *item.findings_mut().unwrap() = agent_core::state::Findings::verifying(agent_core::config::ReviewCount::TWO);
        let context = item
            .findings_mut()
            .and_then(|ledger| ledger.verification_mut())
            .unwrap();
        context.reviewed_head = Some(newer.clone());
    }
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[refused])
        .await
        .unwrap();
    owner.save().await.unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();

    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        0,
        "findings of the older tip are not replayed onto the item reviewed at a newer tip"
    );
    let item = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap();
    assert!(matches!(item.phase(), ItemPhase::Approved { .. }), "{:?}", item.phase());
}

/// Gives the approved item `1.1` of `owner` a verifying ledger, so that a renewal of its allowance is visible.
fn with_verifying_ledger(owner: &mut Owner) {
    let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
    let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
    item.start_findings();
    *item.findings_mut().unwrap() = agent_core::state::Findings::verifying(agent_core::config::ReviewCount::TWO);
}

#[tokio::test]
async fn a_refusal_retried_on_a_later_look_renews_its_allowance_once() {
    let (daemon, mut owner, sinks, tip) = stage_owner(1, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    with_verifying_ledger(&mut owner);
    // No member is free to fix the item: the refusal stays unapplied.
    publish_per_item(&mut owner, true);
    let refused = StageQuestion {
        number: NonZeroU32::MIN,
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state: StageQuestionState::Refused,
        applied: false,
    };
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[refused])
        .await
        .unwrap();
    owner.save().await.unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        0,
        "nothing is renewed without a fix pass"
    );

    // A member is free on a later look: the merge path sends the item back once.
    publish_per_item(&mut owner, false);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let ready = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await
        .unwrap();
    assert!(!ready, "a refused check never lets the merge go on");
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        1,
        "the retry renews the allowance once"
    );
    drop(owner);
    drop(sinks);

    // Another restart does not renew it again: the applied refusal is not replayed.
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner.recover_stage_questions().await.unwrap();
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        1,
        "an applied refusal renews nothing after a restart"
    );
}

#[tokio::test]
async fn a_check_output_with_a_heading_still_makes_an_answerable_stage_question() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "## 1. Tool diagnostic\nstill broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];

    let ready = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await
        .unwrap();

    assert!(!ready, "a failed check holds the merge");
    assert!(
        owner.stage_question_at(&lead.task, &tip).is_some(),
        "the question is kept while its text is answerable"
    );
    let status = owner.parts.state.find_task(&lead.task).unwrap().member.status();
    assert_eq!(
        status,
        TaskStatus::Questions,
        "a heading in the check output must not make the question unusable"
    );
}

/// A question whose file cannot be read back is unusable: the unrecorded sidecar of that question is removed, so no
/// question waits for an answer that cannot come, and the lead is Failed.
#[tokio::test]
async fn an_unusable_stage_question_is_removed_and_leaves_no_waiting_sidecar() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    // Each line of the finding takes 4 bytes in the question (`> a` and a newline) and 3 in the saved report (`a\n`
    // escaped in JSON): the question is over the size limit of a questions file while the report still fits in the
    // stage questions file.
    let oversized = "a\n".repeat(300_000);
    let report = Report {
        findings: vec![agent_core::review_findings::Finding {
            severity: agent_core::review_findings::Severity::Blocker,
            rule: "stage".to_owned(),
            place: "after_pr_published/links".to_owned(),
            text: oversized,
            check: "links passes".to_owned(),
        }],
        answers: Vec::new(),
    };
    let site = crate::daemon::owner::rounds::publish::Site {
        pulls: &pulls,
        team: &team,
        lead: &lead,
    };

    owner
        .ask_stage_question(&site, &pr, &items, &tip, &[], &report)
        .await
        .unwrap();

    assert!(
        owner.stage_question_at(&lead.task, &tip).is_none(),
        "an unusable question leaves no sidecar that waits for an answer"
    );
    let status = owner.parts.state.find_task(&lead.task).unwrap().member.status();
    assert_eq!(status, TaskStatus::Failed, "an unusable question fails the lead");
}

/// [`stage_owner`] with `[repo.stages]` set to `stages`, so a test can name several `after_pr_published` checks.
async fn stage_owner_with_stages(stages: &str) -> (Daemon, Owner, crate::daemon::owner::fixture::Sinks, CommitId) {
    let daemon = Daemon::new(&approved_state(false), None);
    daemon.configure("[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n[review]\nfix_passes = 0\n");
    std::fs::write(daemon.home.root().join("threats.md"), "Read every changed path.").unwrap();
    let rules = daemon.home.rules_dir();
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(rules.join("team-agents.toml"), format!("[repo.stages]\n{stages}\n")).unwrap();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "security-topic", None, "fixture\n");
    super::rig::git(&checkout, &["branch", "main"]);
    let tip: CommitId = super::rig::git(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    super::rig::git(
        &checkout,
        &[
            "update-ref",
            "refs/team-agents/reviewed/security-topic",
            &tip.to_string(),
        ],
    );
    daemon.clock.advance(time::Duration::seconds(10));
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(SecurityCheckState {
            tip: tip.clone(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Passed,
        });
    (daemon, owner, sinks, tip)
}

/// Four failed checks whose logs hold 30 lines of control bytes each: the findings stay bounded, so the question is
/// saved and asked, and the look does not fail on the size of the stage questions file.
#[tokio::test]
async fn failed_checks_with_long_control_lines_still_make_an_answerable_stage_question() {
    let stages = "after_pr_published = [\
        { name = \"links\", run = [\"true\"] }, { name = \"docs\", run = [\"true\"] }, \
        { name = \"spell\", run = [\"true\"] }, { name = \"pdf\", run = [\"true\"] }]";
    let (daemon, mut owner, _sinks, tip) = stage_owner_with_stages(stages).await;
    let log_text = format!("{}\n", "\u{1}".repeat(2000)).repeat(30);
    let mut records = Vec::new();
    for name in ["links", "docs", "spell", "pdf"] {
        let log = daemon.home.root().join(format!("{name}.log"));
        std::fs::write(&log, &log_text).unwrap();
        records.push(StageCheckRecord::new(
            StageName::AfterPrPublished,
            name.parse().unwrap(),
            tip.clone(),
            StageCheckResult::Failed {
                exit_code: NonZeroI32::new(1).unwrap(),
            },
            AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
            at(5),
        ));
    }
    owner.parts.store.save_stage_records(&task(1), &records).await.unwrap();
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];

    let ready = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await
        .unwrap();

    assert!(!ready, "failed checks hold the merge");
    assert!(
        owner.stage_question_at(&lead.task, &tip).is_some(),
        "the question is kept while its text is answerable"
    );
    let status = owner.parts.state.find_task(&lead.task).unwrap().member.status();
    assert_eq!(status, TaskStatus::Questions, "the lead waits for the answer");
}

/// Fills the stage questions file of `task` to within a few kilobytes of its limit: one answered question at another tip
/// holds a finding of 1,047,000 bytes. It is loaded into the owner as a restart loads it.
async fn fill_the_stage_questions_file(owner: &mut Owner, task: &TaskId, pr: PrNumber) {
    let finding = agent_core::review_findings::Finding {
        severity: agent_core::review_findings::Severity::Blocker,
        rule: "stage".to_owned(),
        place: "after_pr_published/links".to_owned(),
        text: "a".repeat(1_047_000),
        check: "links passes at 0123456789abcdef0123456789abcdef01234567".to_owned(),
    };
    let earlier = StageQuestion {
        number: NonZeroU32::new(7).unwrap(),
        tip: "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
        pr,
        items: vec!["1.1".parse().unwrap()],
        report: Report {
            findings: vec![finding],
            answers: Vec::new(),
        },
        state: StageQuestionState::Allowed,
        applied: true,
    };
    owner.parts.store.save_stage_questions(task, &[earlier]).await.unwrap();
    owner.recover_stage_questions().await.unwrap();
}

/// A stage question that does not fit the stage questions file is held: the look neither fails nor asks the human, and
/// the file keeps only what it held before.
#[tokio::test]
async fn a_stage_question_that_does_not_fit_is_held() {
    let stages = "after_pr_published = [{ name = \"links\", run = [\"true\"] }]";
    let (daemon, mut owner, _sinks, tip) = stage_owner_with_stages(stages).await;
    let log_text = format!("{}\n", "x".repeat(2000)).repeat(30);
    let log = daemon.home.root().join("links.log");
    std::fs::write(&log, &log_text).unwrap();
    let record = StageCheckRecord::new(
        StageName::AfterPrPublished,
        "links".parse().unwrap(),
        tip.clone(),
        StageCheckResult::Failed {
            exit_code: NonZeroI32::new(1).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(5),
    );
    owner.parts.store.save_stage_records(&task(1), &[record]).await.unwrap();
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    fill_the_stage_questions_file(&mut owner, &lead.task, pr.number).await;

    let outcome = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await;

    assert!(
        matches!(outcome, Ok(false)),
        "the merge waits and the look goes on: {outcome:?}"
    );
    assert!(
        owner.stage_question_at(&lead.task, &tip).is_none(),
        "no question is kept that the file cannot hold"
    );
    let on_disk = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert_eq!(on_disk.len(), 1, "the file keeps only the question it held before");
    let status = owner.parts.state.find_task(&lead.task).unwrap().member.status();
    assert_ne!(
        status,
        TaskStatus::Questions,
        "the lead is not asked a question that was not kept"
    );
}

/// A restart after a held stage question is not stopped by it: the questions file loads and the look goes on.
#[tokio::test]
async fn a_held_stage_question_does_not_fail_the_restart() {
    let stages = "after_pr_published = [{ name = \"links\", run = [\"true\"] }]";
    let (daemon, mut owner, _sinks, tip) = stage_owner_with_stages(stages).await;
    let log_text = format!("{}\n", "x".repeat(2000)).repeat(30);
    let log = daemon.home.root().join("links.log");
    std::fs::write(&log, &log_text).unwrap();
    let record = StageCheckRecord::new(
        StageName::AfterPrPublished,
        "links".parse().unwrap(),
        tip.clone(),
        StageCheckResult::Failed {
            exit_code: NonZeroI32::new(1).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(5),
    );
    owner.parts.store.save_stage_records(&task(1), &[record]).await.unwrap();
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    fill_the_stage_questions_file(&mut owner, &lead.task, pr.number).await;
    let held = owner
        .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
        .await;
    assert!(matches!(held, Ok(false)), "the look holds the merge: {held:?}");

    let restarted = owner.recover_stage_questions().await;

    assert!(
        matches!(restarted, Ok(())),
        "the restart goes on past a held question: {restarted:?}"
    );
    let on_disk = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert_eq!(on_disk.len(), 1, "the restart keeps the file as it was");
}

/// The byte limit of a task file the store writes and reads (`MAX_TASK_FILE_BYTES` in agent-runtime, private there).
const TASK_FILE_LIMIT: usize = 1 << 20;

/// A refusal waiting in a stage questions file that is exactly at its limit is recovered without failing the restart.
/// The refusal has no fix pass to renew, so it stays unapplied, and no allowance is renewed by a restart or by a second
/// recovery.
#[tokio::test]
async fn a_waiting_refusal_at_the_size_limit_recovers_without_failing_and_renews_nothing() {
    let (daemon, mut owner, sinks, tip) = stage_owner(0, false).await;
    save_failed_check(&owner, &tip, "still broken\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    let reply = owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.task.clone(),
                number: NonZeroU32::MIN,
                answers: answers(&[(1, "b")]),
            },
        )
        .await
        .unwrap();
    assert!(reply.is_ok(), "{reply:?}");
    let renewed = renewed_allowance(&owner, "1.1");
    // The crash between the recorded answer and its sidecar: the sidecar says it waits, and it is padded to the limit.
    let mut questions = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    questions[0].state = StageQuestionState::Waiting;
    questions[0].applied = false;
    let size = serde_json::to_vec_pretty(&questions).unwrap().len();
    let Some(finding) = questions[0].report.findings.first_mut() else {
        panic!("the question keeps its finding");
    };
    finding.text.push_str(&"a".repeat(TASK_FILE_LIMIT - size));
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &questions)
        .await
        .unwrap();
    let path = owner.parts.store.home().stage_questions_file(&lead.task);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), TASK_FILE_LIMIT as u64);
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    let first = owner.recover_stage_questions().await;
    assert!(matches!(first, Ok(())), "the restart goes on: {first:?}");
    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert_eq!(
        saved[0].state,
        StageQuestionState::Refused,
        "the recorded refusal is settled"
    );
    assert!(!saved[0].applied, "a refusal with no fix pass to renew stays unapplied");
    assert_eq!(renewed_allowance(&owner, "1.1"), renewed, "the restart renews nothing");

    let second = owner.recover_stage_questions().await;
    assert!(matches!(second, Ok(())), "a second recovery goes on: {second:?}");
    assert_eq!(
        renewed_allowance(&owner, "1.1"),
        renewed,
        "a second recovery renews nothing again"
    );
}

/// A question of `after_pr_published` at `tip` is not the question of `before_pr_merged` at the same tip: an answer of
/// one stage must not pass the other.
#[tokio::test]
async fn a_question_of_one_stage_is_not_the_question_of_another_at_the_same_tip() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let question = StageQuestion {
        number: NonZeroU32::new(1).unwrap(),
        tip: tip.clone(),
        pr: pr.number,
        items: vec!["1.1".parse().unwrap()],
        report: Report {
            findings: vec![agent_core::review_findings::Finding {
                severity: agent_core::review_findings::Severity::Blocker,
                rule: "stage".to_owned(),
                place: "after_pr_published/links".to_owned(),
                text: "the link is broken".to_owned(),
                check: "links passes".to_owned(),
            }],
            answers: Vec::new(),
        },
        state: StageQuestionState::Allowed,
        applied: true,
    };
    owner
        .watch
        .stage_questions
        .entry(lead.task.clone())
        .or_default()
        .push(question);

    assert!(
        owner
            .stage_question_for(&lead.task, &tip, StageName::AfterPrPublished)
            .is_some(),
        "the question is the question of its own stage"
    );
    assert!(
        owner
            .stage_question_for(&lead.task, &tip, StageName::BeforePrMerged)
            .is_none(),
        "a question of after_pr_published is not answered for before_pr_merged"
    );
}

/// The checkout of the item of `stage_owner`, where the test commits stand for approved tips and merge results.
fn checkout_of(daemon: &Daemon) -> std::path::PathBuf {
    daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1))
}

/// Commits an empty commit with `message` on top of `base` in `checkout`; returns it.
fn commit_on(checkout: &std::path::Path, base: &CommitId, message: &str) -> CommitId {
    super::rig::git(checkout, &["checkout", "-q", "--detach", &base.to_string()]);
    super::rig::git(checkout, &["commit", "-q", "--allow-empty", "-m", message]);
    super::rig::git(checkout, &["rev-parse", "HEAD"]).parse().unwrap()
}

/// A failed `before_pr_merged` question of `1.1` at `merge` (the merge result of an approved tip).
fn before_merge_question(merge: &CommitId, pr: PrNumber) -> StageQuestion {
    StageQuestion {
        number: NonZeroU32::MIN,
        tip: merge.clone(),
        pr,
        items: vec!["1.1".parse().unwrap()],
        report: Report {
            findings: vec![agent_core::review_findings::Finding {
                severity: agent_core::review_findings::Severity::Blocker,
                rule: "stage".to_owned(),
                place: "before_pr_merged/fail-check".to_owned(),
                text: "the merge is broken".to_owned(),
                check: "fail-check passes".to_owned(),
            }],
            answers: Vec::new(),
        },
        state: StageQuestionState::Refused,
        applied: false,
    }
}

/// Points the approval of `1.1` of `stage_owner` at `tip`.
fn approve_at(owner: &mut Owner, tip: &CommitId) {
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(SecurityCheckState {
            tip: tip.clone(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Passed,
        });
}

/// A refusal of a `before_pr_merged` question applies to the item whose approved tip is in the merge it judges: the
/// approved tip is the parent of the gated merge result, not the merge itself.
#[tokio::test]
async fn a_refusal_applies_to_the_items_whose_approved_tip_is_in_the_merge_it_judges() {
    let (daemon, owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let merge = commit_on(&checkout_of(&daemon), &tip, "merge of the base");
    let question = before_merge_question(&merge, approved_pr(&owner).number);

    let pending = owner.pending_refusal(&team, &question, &lead).await.unwrap();

    assert_eq!(
        pending.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec!["1.1".parse::<ItemId>().unwrap()],
        "the item approved at the tip of the merge is refused"
    );
}

/// A review of a newer tip after the merge makes the refused findings stale: the item is not sent back by them.
#[tokio::test]
async fn a_refusal_is_not_applied_to_an_item_approved_at_a_newer_tip_than_its_merge() {
    let (daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let merge = commit_on(&checkout_of(&daemon), &tip, "merge of the base");
    let newer = commit_on(&checkout_of(&daemon), &tip, "a fix after the merge");
    approve_at(&mut owner, &newer);
    let question = before_merge_question(&merge, approved_pr(&owner).number);

    let pending = owner.pending_refusal(&team, &question, &lead).await.unwrap();

    assert!(
        pending.is_empty(),
        "a newer approved tip is not refused by the old findings"
    );
}

/// A refusal of a `before_pr_merged` question sends its item back to fix the gated output, and the allowance is
/// renewed once, also across a restart after the answer.
#[tokio::test]
async fn a_refused_before_merge_question_sends_the_item_back_with_its_gated_output() {
    let mut rig = fixing_rig(1).await;
    let script = "printf 'first line\\nlast line of check output\\n'; exit 1";
    let run = serde_json::to_string(script).unwrap();
    rig.write_rules(&format!(
        "[repo.stages]\nbefore_pr_merged = [{{ name = \"always-fails\", run = [\"sh\", \"-c\", {run}] }}]\n"
    ));
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\npublication = \"per-item\"\n"),
    )
    .unwrap();
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.state_where("item 1.1 to be approved", |state| {
        state
            .teams()
            .first()
            .and_then(|team| team.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
    })
    .await;
    std::fs::write(rig.repo.join("new-base.txt"), "base advanced\n").unwrap();
    super::rig::git(&rig.repo, &["add", "new-base.txt"]);
    super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    let question = rig.home.questions_file(&lead, NonZeroU32::MIN);
    rig.wait_for("the before_pr_merged question", || question.exists())
        .await;
    answer(&rig, &lead, 1, "b").await;
    rig.item_where("1.1", "fixing again", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let prompt = rig.prompt(&lead, 3).await;
    let merged = rig.github.pulls()[0].merged;
    let renewed = allowance_in(&rig.state(), "1.1");
    rig.stop().await.unwrap();
    rig.start().await;
    rig.item_where("1.1", "fixing after a restart", |phase| {
        matches!(phase, ItemPhase::Fixing { .. })
    })
    .await;
    let after_restart = allowance_in(&rig.state(), "1.1");
    rig.stop().await.unwrap();

    assert!(!merged, "a refused check must not merge");
    assert!(
        prompt.contains("The before_pr_merged check always-fails of this repository failed at"),
        "{prompt}"
    );
    assert!(prompt.contains("last line of check output"), "{prompt}");
    assert_eq!(renewed, 1, "the refusal renews the allowance once");
    assert_eq!(after_restart, renewed, "a restart does not renew it again");
}

/// The extra fix passes of item `id` in `state`.
fn allowance_in(state: &State, id: &str) -> u32 {
    state
        .teams()
        .first()
        .and_then(|team| team.item(id.parse().unwrap()))
        .and_then(|item| item.findings())
        .and_then(|ledger| ledger.verification())
        .map_or(0, |context| context.extra_fix_passes)
}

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

/// A refusal whose ancestry cannot be checked, because its tip is not a commit of the repository, stays unapplied and
/// does not stop the daemon at its restart: the refusal is looked at again later.
#[tokio::test]
async fn a_refusal_whose_ancestry_cannot_be_checked_stays_unapplied_at_restart() {
    let (daemon, mut owner, sinks, tip) = stage_owner(0, false).await;
    approve_at(&mut owner, &tip);
    owner.save().await.unwrap();
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let unknown: CommitId = "1111111111111111111111111111111111111111".parse().unwrap();
    let question = before_merge_question(&unknown, approved_pr(&owner).number);
    owner
        .parts
        .store
        .save_stage_questions(&lead.task, &[question])
        .await
        .unwrap();
    drop(owner);
    drop(sinks);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    owner
        .recover_stage_questions()
        .await
        .expect("a refusal that cannot be judged does not fail the restart");

    let saved = owner.parts.store.load_stage_questions(&lead.task).await.unwrap();
    assert!(!saved[0].applied, "the refusal stays unapplied for a later look");
}
